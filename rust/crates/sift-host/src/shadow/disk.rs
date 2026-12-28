//! `ShadowDisk`: primary in-memory shadow disk with O(1) lifecycle invariant enforcement.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_alloc::{BudgetClass, MemPressure};

use crate::page_guard::{
    AllocatedExtent, BlockNo, CommitProof, ExtentRange, ExtentReleaser, LeasedPage,
    SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET, XlogHandle, XlogImageMode, page_pd_lower,
    page_pd_special, page_pd_upper,
};
use crate::{
    Host, MemHost, RelHandle, SiftError, TrackerHandle, mem_hash_bytes, scaled_budget_bytes,
};

use super::{BlockOwnerKind, BlockState, ShadowInner, StagedPage};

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

    /// Number of physical blocks currently tracked (`0..nblocks`).
    pub fn nblocks(&self) -> u32 {
        self.lock_inner().nblocks()
    }

    /// Allocates a contiguous extent of `nblocks` blocks, transitioning each
    /// block from `Free` or `Unallocated` -> `AllocatedUncommitted`.
    ///
    /// Reuses a contiguous `Free` or `Unallocated` run if available; otherwise
    /// extends the disk.
    pub fn alloc_extent(&self, nblocks: u32) -> Result<AllocatedExtent, SiftError> {
        if nblocks == 0 {
            return Err(SiftError::invalid("alloc_extent nblocks must be non-zero"));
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
            Err(SiftError::canceled())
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
            return Err(SiftError::new(crate::SiftErrorKind::HostPropagate {
                msg: format!("injected read failure at block {blkno}"),
                detail: String::new(),
                hint: String::new(),
            }));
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
