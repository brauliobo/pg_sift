//! `ShadowDisk`: primary in-memory shadow disk with O(1) lifecycle invariant enforcement.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_alloc::{BudgetClass, MemPressure};

use crate::page_guard::{
    AllocatedExtent, BlockNo, CommitProof, ExtentRange, ExtentReleaser, LeasedPage,
    QuarantinedExtent, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET, XlogHandle, XlogImageMode,
    page_pd_lower, page_pd_special, page_pd_upper,
};
use crate::{
    Host, MemHost, RelHandle, SiftError, TrackerHandle, mem_hash_bytes, scaled_budget_bytes,
};

use super::{BlockOwnerKind, BlockState, BlockStateCounts, ShadowInner, StagedPage, StandbyView};

/// Memory-simulated shadow disk extending `MemHost` semantics with O(1)
/// per-block lifecycle guards, crash snapshots, and standby replay views.
#[derive(Debug)]
pub struct ShadowDisk {
    inner: Mutex<ShadowInner>,
    canceled: AtomicBool,
    fail_blkno: AtomicU32,
    pressure: AtomicU8,
    budget_bytes: AtomicUsize,
    logs: Mutex<Vec<(u8, String)>>,
}

impl ShadowDisk {
    pub const NO_FAIL_BLK: u32 = MemHost::NO_FAIL_BLK;

    /// Creates an empty shadow disk with 0 blocks (LSN 0).
    pub fn new() -> Self {
        Self::with_unallocated(0)
    }

    /// Creates a shadow disk pre-sized to `nblocks` blocks in `Unallocated` state.
    pub fn with_unallocated(nblocks: u32) -> Self {
        Self::from_inner(ShadowInner::new_with_state(
            nblocks,
            BlockState::Unallocated,
        ))
    }

    /// Creates a shadow disk pre-sized to `nblocks` blocks in `Free` state.
    pub fn with_free_blocks(nblocks: u32) -> Self {
        Self::from_inner(ShadowInner::new_with_state(nblocks, BlockState::Free))
    }

    fn from_inner(inner: ShadowInner) -> Self {
        Self {
            inner: Mutex::new(inner),
            canceled: AtomicBool::new(false),
            fail_blkno: AtomicU32::new(Self::NO_FAIL_BLK),
            pressure: AtomicU8::new(MemPressure::Ok as u8),
            budget_bytes: AtomicUsize::new(4 * 1024 * 1024),
            logs: Mutex::new(Vec::new()),
        }
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, ShadowInner> {
        let Ok(g) = self.inner.lock() else {
            panic!("ShadowDisk lock poisoned");
        };
        g
    }

    /// Enables or disables simulated PostgreSQL `GenericXLog` `[pd_lower, pd_upper)`
    /// hole zeroing on delta commits.
    pub fn set_replay_zero_hole(&self, enabled: bool) {
        self.lock_inner().replay_zero_hole = enabled;
    }

    pub fn set_canceled(&self, canceled: bool) {
        self.canceled.store(canceled, Ordering::Release);
    }

    pub fn set_fail_blkno(&self, blkno: u32) {
        self.fail_blkno.store(blkno, Ordering::Release);
    }

    pub fn set_pressure(&self, pressure: MemPressure) {
        self.pressure.store(pressure as u8, Ordering::Release);
    }

    pub fn set_budget_bytes(&self, bytes: usize) {
        self.budget_bytes.store(bytes, Ordering::Release);
    }

    pub fn take_logs(&self) -> Vec<(u8, String)> {
        match self.logs.lock() {
            Ok(mut guard) => core::mem::take(&mut *guard),
            Err(_) => Vec::new(),
        }
    }

    /// Number of physical blocks currently tracked (`0..nblocks`).
    pub fn nblocks(&self) -> u32 {
        self.lock_inner().nblocks()
    }

    /// Current committed WAL LSN.
    pub fn current_lsn(&self) -> u64 {
        self.lock_inner().current_lsn
    }

    /// Number of aborted WAL transactions observed.
    pub fn aborted_xlogs(&self) -> u64 {
        self.lock_inner().aborted_xlogs
    }

    /// Returns the O(1) current state of `blkno` (`Unallocated` if `>= nblocks`).
    pub fn block_state(&self, blkno: BlockNo) -> BlockState {
        let inner = self.lock_inner();
        inner
            .states
            .get(blkno.as_usize())
            .copied()
            .unwrap_or(BlockState::Unallocated)
    }

    /// Returns O(1) counts across all block states.
    pub fn block_counts(&self) -> BlockStateCounts {
        self.lock_inner().counts
    }

    /// Asserts in O(1) that `sum(all state counts) == nblocks`.
    pub fn assert_conservation(&self) {
        self.lock_inner().assert_conservation();
    }

    /// Asserts in O(1) that `Live ∪ Leased ∪ Quarantined ∪ Free == 0..nblocks`
    /// (zero `Unallocated` and zero `AllocatedUncommitted` blocks).
    pub fn assert_strict_conservation(&self) {
        let inner = self.lock_inner();
        inner.assert_conservation();
        assert_eq!(
            inner.counts.unallocated, 0,
            "strict block conservation violated: {} Unallocated blocks remain",
            inner.counts.unallocated
        );
        assert_eq!(
            inner.counts.allocated_uncommitted, 0,
            "strict block conservation violated: {} AllocatedUncommitted blocks remain",
            inner.counts.allocated_uncommitted
        );
        assert_eq!(
            inner.counts.managed_total(),
            inner.states.len(),
            "strict block conservation violated: Live ∪ Leased ∪ Quarantined ∪ Free != 0..nblocks"
        );
    }

    /// Performs a full O(n) audit confirming the O(1) counters match the exact
    /// per-block state array.
    pub fn verify_full_conservation(&self) {
        let inner = self.lock_inner();
        let mut audited = BlockStateCounts::default();
        for &st in &inner.states {
            audited.inc(st);
        }
        assert_eq!(
            audited, inner.counts,
            "O(1) shadow state counters drifted from per-block state table"
        );
        assert_eq!(audited.total(), inner.pages.len());
    }

    /// Extends the disk by `count` blocks in `Unallocated` state.
    pub fn extend_unallocated(&self, count: u32) -> Result<ExtentRange, SiftError> {
        if count == 0 {
            return Err(SiftError::InvalidParam {
                msg: "extend_unallocated count must be non-zero".to_owned(),
            });
        }
        let mut inner = self.lock_inner();
        Ok(inner.extend_unallocated(count))
    }

    /// Allocates a contiguous extent of `nblocks` blocks, transitioning each
    /// block from `Free` or `Unallocated` -> `AllocatedUncommitted`.
    ///
    /// Reuses a contiguous `Free` or `Unallocated` run if available; otherwise
    /// extends the disk.
    pub fn alloc_extent(&self, nblocks: u32) -> Result<AllocatedExtent, SiftError> {
        if nblocks == 0 {
            return Err(SiftError::InvalidParam {
                msg: "alloc_extent nblocks must be non-zero".to_owned(),
            });
        }
        let mut inner = self.lock_inner();
        let need = nblocks as usize;

        // First look for a contiguous run of `Free` or `Unallocated` blocks.
        let mut run_start = 0usize;
        let mut run_len = 0usize;
        let mut found: Option<u32> = None;
        for (i, &st) in inner.states.iter().enumerate() {
            if matches!(st, BlockState::Free | BlockState::Unallocated) {
                if run_len == 0 {
                    run_start = i;
                }
                run_len += 1;
                if run_len == need {
                    found = Some(run_start as u32);
                    break;
                }
            } else {
                run_len = 0;
            }
        }

        let start = match found {
            Some(s) => BlockNo::new(s),
            None => inner.extend_unallocated(nblocks).start,
        };

        let ext = AllocatedExtent::new(start, nblocks)?;
        for blk in ext.blocks() {
            inner.set_state(blk, BlockState::AllocatedUncommitted);
        }
        inner.assert_conservation();
        Ok(ext)
    }

    /// Allocates a specific range `[start, start + nblocks)`, extending the disk
    /// if necessary. Panics if any block in the range is already allocated, live,
    /// leased, or quarantined.
    pub fn alloc_extent_at(
        &self,
        start: BlockNo,
        nblocks: u32,
    ) -> Result<AllocatedExtent, SiftError> {
        let ext = AllocatedExtent::new(start, nblocks)?;
        let mut inner = self.lock_inner();
        let end = ext.range().end_raw();
        if end > inner.nblocks() {
            let grow = end - inner.nblocks();
            inner.extend_unallocated(grow);
        }
        for blk in ext.blocks() {
            let st = inner.states[blk.as_usize()];
            match st {
                BlockState::Unallocated | BlockState::Free => {}
                other => {
                    panic!(
                        "on-disk double-allocation: block {} is already {:?}",
                        blk.as_u32(),
                        other
                    );
                }
            }
        }
        for blk in ext.blocks() {
            inner.set_state(blk, BlockState::AllocatedUncommitted);
        }
        inner.assert_conservation();
        Ok(ext)
    }

    /// Promotes a committed extent from `AllocatedUncommitted -> Live { owner_kind, generation }`.
    ///
    /// Requires a [`CommitProof`] minted by [`crate::XlogGuard::commit`].
    /// Also updates the snapshot at `proof.lsn()` when `proof.lsn() == current_lsn`
    /// so crash-rollback and standby views at that LSN observe the committed
    /// ownership metadata atomically.
    pub fn promote_to_live(
        &self,
        ext: AllocatedExtent,
        proof: &CommitProof,
        owner_kind: BlockOwnerKind,
        generation: u64,
    ) -> ExtentRange {
        let mut inner = self.lock_inner();
        assert!(
            proof.lsn() <= inner.current_lsn,
            "CommitProof LSN {} exceeds ShadowDisk current LSN {}",
            proof.lsn(),
            inner.current_lsn
        );
        let range = ext.into_committed(proof);
        for blk in range.blocks() {
            let st = inner.states[blk.as_usize()];
            assert!(
                matches!(st, BlockState::AllocatedUncommitted),
                "invalid state transition on block {}: expected AllocatedUncommitted, found {:?}",
                blk.as_u32(),
                st
            );
            inner.set_state(
                blk,
                BlockState::Live {
                    owner_kind,
                    generation,
                },
            );
        }
        if proof.lsn() == inner.current_lsn {
            inner.record_snapshot();
        }
        inner.assert_conservation();
        range
    }

    /// Consumes a single-block [`AllocatedExtent`] and transitions it from
    /// `AllocatedUncommitted -> Leased { slot }`.
    pub fn lease_allocated(
        &self,
        ext: AllocatedExtent,
        slot: u32,
    ) -> Result<LeasedPage, SiftError> {
        let leased = ext.into_leased(slot)?;
        let blkno = leased.blkno();
        let mut inner = self.lock_inner();
        let idx = blkno.as_usize();
        assert!(
            idx < inner.states.len(),
            "cannot lease out-of-range Unallocated block {}",
            blkno.as_u32()
        );
        let st = inner.states[idx];
        assert_eq!(
            st,
            BlockState::AllocatedUncommitted,
            "invalid lease_allocated transition on block {}: expected AllocatedUncommitted, found {:?}",
            blkno.as_u32(),
            st
        );
        inner.set_state(blkno, BlockState::Leased { slot });
        inner.assert_conservation();
        Ok(leased)
    }

    /// Transitions a `Live` or `AllocatedUncommitted` block into `Leased { slot }`.
    pub fn lease_block(&self, blkno: BlockNo, slot: u32) -> Result<LeasedPage, SiftError> {
        let leased = LeasedPage::new(blkno, slot)?;
        let mut inner = self.lock_inner();
        let idx = blkno.as_usize();
        assert!(
            idx < inner.states.len(),
            "cannot lease out-of-range Unallocated block {}",
            blkno.as_u32()
        );
        match inner.states[idx] {
            BlockState::AllocatedUncommitted | BlockState::Live { .. } => {
                inner.set_state(blkno, BlockState::Leased { slot });
            }
            other => {
                panic!(
                    "invalid lease transition on block {}: cannot lease {:?} block",
                    blkno.as_u32(),
                    other
                );
            }
        }
        inner.assert_conservation();
        Ok(leased)
    }

    /// Transitions a `Leased { slot }` page into `Live { owner_kind, generation }`
    /// once published by a WAL commit.
    pub fn commit_leased(
        &self,
        leased: LeasedPage,
        proof: &CommitProof,
        owner_kind: BlockOwnerKind,
        generation: u64,
    ) -> BlockNo {
        let mut inner = self.lock_inner();
        assert!(
            proof.lsn() <= inner.current_lsn,
            "CommitProof LSN {} exceeds ShadowDisk current LSN {}",
            proof.lsn(),
            inner.current_lsn
        );
        let expected_slot = leased.slot();
        let blkno = leased.into_committed(proof);
        let st = inner.states[blkno.as_usize()];
        assert_eq!(
            st,
            BlockState::Leased {
                slot: expected_slot
            },
            "invalid commit_leased transition on block {}",
            blkno.as_u32()
        );
        inner.set_state(
            blkno,
            BlockState::Live {
                owner_kind,
                generation,
            },
        );
        if proof.lsn() == inner.current_lsn {
            inner.record_snapshot();
        }
        inner.assert_conservation();
        blkno
    }

    /// Retires a `Live` or `Leased` extent into `Quarantined { safe_xid }`.
    ///
    /// Panics immediately in O(1) on `Quarantined -> Quarantined` or
    /// `Free -> Quarantined` (on-disk double-free).
    pub fn quarantine_extent(&self, range: ExtentRange, safe_xid: u64) -> QuarantinedExtent {
        let mut inner = self.lock_inner();
        for blk in range.blocks() {
            let idx = blk.as_usize();
            assert!(
                idx < inner.states.len(),
                "cannot quarantine Unallocated block {}",
                blk.as_u32()
            );
            match inner.states[idx] {
                BlockState::Live { .. } | BlockState::Leased { .. } => {
                    inner.set_state(blk, BlockState::Quarantined { safe_xid });
                }
                BlockState::Quarantined { .. } => {
                    panic!(
                        "on-disk double-free: block {} is already Quarantined",
                        blk.as_u32()
                    );
                }
                BlockState::Free => {
                    panic!(
                        "on-disk double-free: block {} is already Free",
                        blk.as_u32()
                    );
                }
                BlockState::Unallocated => {
                    panic!(
                        "invalid transition: cannot quarantine Unallocated block {}",
                        blk.as_u32()
                    );
                }
                BlockState::AllocatedUncommitted => {
                    panic!(
                        "invalid transition: AllocatedUncommitted block {} must be released uncommitted, not quarantined",
                        blk.as_u32()
                    );
                }
            }
        }
        inner.assert_conservation();
        QuarantinedExtent::from_range(range, safe_xid)
    }

    /// Moves an affine [`LeasedPage`] directly into `Quarantined { safe_xid }`.
    pub fn quarantine_leased(&self, leased: LeasedPage, safe_xid: u64) -> QuarantinedExtent {
        let blkno = leased.blkno();
        let slot = leased.slot();
        let mut inner = self.lock_inner();
        let st = inner.states[blkno.as_usize()];
        assert_eq!(
            st,
            BlockState::Leased { slot },
            "invalid quarantine_leased transition on block {}",
            blkno.as_u32()
        );
        inner.set_state(blkno, BlockState::Quarantined { safe_xid });
        inner.assert_conservation();
        leased.into_quarantined(safe_xid)
    }

    /// Reclaims a [`QuarantinedExtent`] into `Free` once `horizon_xid >= safe_xid`.
    ///
    /// Returns `Err(quarantined)` untouched if `horizon_xid < safe_xid`.
    /// Panics immediately in O(1) if any block is already `Free` (double-free).
    pub fn reclaim_quarantined(
        &self,
        quarantined: QuarantinedExtent,
        horizon_xid: u64,
    ) -> Result<ExtentRange, QuarantinedExtent> {
        let range = quarantined.try_reclaim(horizon_xid)?;
        let mut inner = self.lock_inner();
        for blk in range.blocks() {
            let idx = blk.as_usize();
            match inner.states[idx] {
                BlockState::Quarantined { .. } => {
                    inner.set_state(blk, BlockState::Free);
                    inner.pages[idx].fill(0xFE);
                }
                BlockState::Free => {
                    panic!(
                        "on-disk double-free: block {} is already Free",
                        blk.as_u32()
                    );
                }
                other => {
                    panic!(
                        "invalid reclaim transition on block {}: expected Quarantined, found {:?}",
                        blk.as_u32(),
                        other
                    );
                }
            }
        }
        inner.assert_conservation();
        Ok(range)
    }

    /// Directly frees a `Quarantined` or `AllocatedUncommitted` block.
    ///
    /// Panics immediately in O(1) on `Free -> Free` (on-disk double-free) or
    /// freeing a `Live` / `Leased` / `Unallocated` block.
    pub fn free_block(&self, blkno: BlockNo) {
        let mut inner = self.lock_inner();
        let idx = blkno.as_usize();
        assert!(
            idx < inner.states.len(),
            "invalid free: Unallocated block {}",
            blkno.as_u32()
        );
        match inner.states[idx] {
            BlockState::Quarantined { .. } | BlockState::AllocatedUncommitted => {
                inner.set_state(blkno, BlockState::Free);
                inner.pages[idx].fill(0xFE);
            }
            BlockState::Free => {
                panic!(
                    "on-disk double-free: block {} is already Free",
                    blkno.as_u32()
                );
            }
            BlockState::Unallocated => {
                panic!("invalid free: block {} is Unallocated", blkno.as_u32());
            }
            BlockState::Live { .. } => {
                panic!(
                    "unsafe free: Live block {} must be quarantined before freeing",
                    blkno.as_u32()
                );
            }
            BlockState::Leased { .. } => {
                panic!(
                    "unsafe free: Leased block {} must be returned or quarantined before freeing",
                    blkno.as_u32()
                );
            }
        }
        inner.assert_conservation();
    }

    /// Returns all committed LSNs that have recorded crash/standby snapshots.
    pub fn snapshot_lsns(&self) -> Vec<u64> {
        self.lock_inner().snapshots.keys().copied().collect()
    }

    /// Simulates a hard crash and WAL recovery at `lsn`, rolling `self` back
    /// to the exact disk image and block states committed at or before `lsn`.
    ///
    /// Aborts any active in-flight WAL transactions and discards all commits
    /// with `commit_lsn > lsn`.
    pub fn simulate_crash_at(&self, lsn: u64) -> Result<(), SiftError> {
        let mut inner = self.lock_inner();
        let snap = inner.snapshot_at(lsn, "cannot simulate crash at LSN")?;
        inner.pages = snap.pages;
        inner.states = snap.states;
        inner.counts = snap.counts;
        inner.current_lsn = snap.lsn;
        inner.active_xlogs.clear();
        inner.snapshots.retain(|&k, _| k <= snap.lsn);
        inner.assert_conservation();
        Ok(())
    }

    /// Produces an independent `ShadowDisk` crashed/recovered to `lsn`, without
    /// mutating `self` (enables crash-at-every-WAL-commit loops in `cargo test`).
    pub fn clone_at_lsn(&self, lsn: u64) -> Result<Self, SiftError> {
        let inner = self.lock_inner();
        let snap = inner.snapshot_at(lsn, "cannot clone at LSN")?;
        let snapshots = inner
            .snapshots
            .range(..=snap.lsn)
            .map(|(&k, v)| (k, v.clone()))
            .collect();
        let cloned = ShadowInner {
            pages: snap.pages,
            states: snap.states,
            counts: snap.counts,
            current_lsn: snap.lsn,
            next_xlog_id: inner.next_xlog_id,
            active_xlogs: HashMap::new(),
            snapshots,
            aborted_xlogs: 0,
            replay_zero_hole: inner.replay_zero_hole,
        };
        Ok(Self::from_inner(cloned))
    }

    /// Returns a read-only [`StandbyView`] replayed up to `replay_lsn`.
    ///
    /// Allows testing lagging standby readers against blocks that have since
    /// been quarantined or reclaimed on the primary, while still enforcing
    /// on-disk UAF panics for blocks that were `Free` or `Unallocated` at
    /// `replay_lsn`.
    pub fn standby_view(&self, replay_lsn: u64) -> Result<StandbyView, SiftError> {
        let inner = self.lock_inner();
        let snap = inner.snapshot_at(replay_lsn, "standby replay_lsn")?;
        Ok(StandbyView::new(
            replay_lsn,
            snap,
            self.budget_bytes.load(Ordering::Acquire),
        ))
    }
}

impl Default for ShadowDisk {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtentReleaser for ShadowDisk {
    fn release_uncommitted_extent(&self, ext: AllocatedExtent) {
        let range = ext.into_released();
        let mut inner = self.lock_inner();
        for blk in range.blocks() {
            let idx = blk.as_usize();
            let st = inner.states[idx];
            assert_eq!(
                st,
                BlockState::AllocatedUncommitted,
                "on-disk double-release: expected AllocatedUncommitted on block {}, found {:?}",
                blk.as_u32(),
                st
            );
            inner.set_state(blk, BlockState::Free);
            inner.pages[idx].fill(0xFE);
        }
        inner.assert_conservation();
    }

    fn release_uncommitted_leased(&self, page: LeasedPage) {
        let (blkno, slot) = page.into_returned();
        let mut inner = self.lock_inner();
        let idx = blkno.as_usize();
        let st = inner.states[idx];
        assert_eq!(
            st,
            BlockState::Leased { slot },
            "on-disk double-release: expected Leased(slot={slot}) on block {}, found {:?}",
            blkno.as_u32(),
            st
        );
        inner.set_state(blkno, BlockState::Free);
        inner.pages[idx].fill(0xFE);
        inner.assert_conservation();
    }
}

impl Host for ShadowDisk {
    fn interrupt_pending(&self) -> bool {
        self.canceled.load(Ordering::Acquire)
    }

    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        if self.canceled.load(Ordering::Acquire) {
            Err(SiftError::Canceled)
        } else {
            Ok(())
        }
    }

    fn mem_pressure(&self, _tracker: Option<TrackerHandle>, _exact: bool) -> MemPressure {
        MemPressure::from_u8(self.pressure.load(Ordering::Acquire))
    }

    fn mem_budget_bytes(&self, _class: BudgetClass, npart: i32, nops: i32) -> usize {
        scaled_budget_bytes(self.budget_bytes.load(Ordering::Acquire), npart, nops)
    }

    fn pin_heap(&self) {}

    fn read_page(
        &self,
        _rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        let inner = self.lock_inner();
        // Always enforce on-disk UAF first so reads of Free/Unallocated blocks panic immediately.
        inner.check_readable(BlockNo::new(blkno));
        if blkno == self.fail_blkno.load(Ordering::Acquire) {
            return Err(SiftError::HostPropagate {
                msg: format!("injected read failure at block {blkno}"),
                detail: String::new(),
                hint: String::new(),
            });
        }
        dst.copy_from_slice(&inner.pages[blkno as usize]);
        Ok(())
    }

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        mem_hash_bytes(data, seed)
    }

    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64 {
        mem_hash_bytes(&k.to_le_bytes(), seed)
    }

    fn lz4_compress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported(
            "ShadowDisk does not provide LZ4 compression",
            "Use CAbiHost for compression tests.",
        ))
    }

    fn lz4_decompress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported(
            "ShadowDisk does not provide LZ4 decompression",
            "Use CAbiHost for decompression tests.",
        ))
    }

    fn zstd_compress(&self, _src: &[u8], _level: i32, _dst: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported(
            "ShadowDisk does not provide zstd compression",
            "Use CAbiHost for compression tests.",
        ))
    }

    fn zstd_decompress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported(
            "ShadowDisk does not provide zstd decompression",
            "Use CAbiHost for decompression tests.",
        ))
    }

    fn log(&self, level: u8, msg: &str) {
        if let Ok(mut guard) = self.logs.lock() {
            guard.push((level, msg.to_owned()));
        }
    }

    fn xlog_start(&self, _rel: RelHandle) -> Result<XlogHandle, SiftError> {
        let mut inner = self.lock_inner();
        let id = inner.next_xlog_id;
        inner.next_xlog_id = inner.next_xlog_id.wrapping_add(1).max(1);
        inner.active_xlogs.insert(id, Vec::new());
        Ok(XlogHandle(id))
    }

    fn xlog_stage_page(
        &self,
        xlog: XlogHandle,
        _rel: RelHandle,
        blkno: BlockNo,
        mode: XlogImageMode,
        page: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        let mut inner = self.lock_inner();
        if !inner.active_xlogs.contains_key(&xlog.0) {
            panic!(
                "WAL violation: attempted to write block {} outside an active XlogTx (handle={})",
                blkno.as_u32(),
                xlog.0
            );
        }
        let idx = blkno.as_usize();
        if idx >= inner.states.len() {
            panic!(
                "WAL violation: attempted to write Unallocated block {} (nblocks={})",
                blkno.as_u32(),
                inner.states.len()
            );
        }
        let bad = match inner.states[idx] {
            BlockState::Unallocated => Some("Unallocated"),
            BlockState::Free => Some("Free"),
            BlockState::Quarantined { .. } => Some("Quarantined"),
            BlockState::AllocatedUncommitted
            | BlockState::Live { .. }
            | BlockState::Leased { .. } => None,
        };
        if let Some(label) = bad {
            panic!(
                "WAL violation: attempted to write {label} block {}",
                blkno.as_u32()
            );
        }

        if let Some(staged) = inner.active_xlogs.get_mut(&xlog.0) {
            staged.push((blkno, StagedPage { mode, page: *page }));
        }
        Ok(())
    }

    fn xlog_finish(&self, xlog: XlogHandle) -> Result<u64, SiftError> {
        let mut inner = self.lock_inner();
        let Some(staged) = inner.active_xlogs.remove(&xlog.0) else {
            panic!(
                "WAL violation: xlog_finish called without an active XlogTx (handle={})",
                xlog.0
            );
        };

        let zero_hole = inner.replay_zero_hole;
        for (blkno, mut entry) in staged {
            if zero_hole && entry.mode == XlogImageMode::Delta {
                let lower = page_pd_lower(&entry.page);
                let upper = page_pd_upper(&entry.page);
                let special = page_pd_special(&entry.page);
                if special == SIFT_PAGE_SPECIAL_OFFSET
                    && lower >= SIFT_PAGE_DATA_OFFSET
                    && lower <= upper
                    && upper <= special
                {
                    entry.page[lower as usize..upper as usize].fill(0);
                }
            }
            inner.pages[blkno.as_usize()] = entry.page;
        }

        inner.current_lsn += 1;
        let lsn = inner.current_lsn;
        inner.record_snapshot();
        inner.assert_conservation();
        Ok(lsn)
    }

    fn xlog_abort(&self, xlog: XlogHandle) {
        if let Ok(mut inner) = self.inner.lock()
            && inner.active_xlogs.remove(&xlog.0).is_some()
        {
            inner.aborted_xlogs += 1;
        }
    }
}
