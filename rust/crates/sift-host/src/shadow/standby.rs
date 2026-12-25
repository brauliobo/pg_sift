//! `StandbyView`: read-only standby replay snapshot of a [`super::ShadowDisk`].

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_alloc::{BudgetClass, MemPressure};

use crate::page_guard::{BlockNo, XlogHandle};
use crate::{Host, RelHandle, SiftError, TrackerHandle, mem_hash_bytes, scaled_budget_bytes};

use super::{BlockState, BlockStateCounts, DiskSnapshot};

/// Read-only standby replay view of a [`super::ShadowDisk`] at a specific `replay_lsn`.
///
/// Implements [`Host`] so read-only storage scans can run directly against a
/// lagging standby with full O(1) on-disk UAF enforcement.
#[derive(Debug)]
pub struct StandbyView {
    replay_lsn: u64,
    snapshot: DiskSnapshot,
    canceled: AtomicBool,
    budget_bytes: AtomicUsize,
}

impl StandbyView {
    pub(super) fn new(replay_lsn: u64, snapshot: DiskSnapshot, budget_bytes: usize) -> Self {
        Self {
            replay_lsn,
            snapshot,
            canceled: AtomicBool::new(false),
            budget_bytes: AtomicUsize::new(budget_bytes),
        }
    }

    /// Target replay LSN requested when constructing this view.
    #[inline]
    pub const fn replay_lsn(&self) -> u64 {
        self.replay_lsn
    }

    /// Exact commit LSN of the underlying snapshot (`<= replay_lsn`).
    #[inline]
    pub const fn applied_lsn(&self) -> u64 {
        self.snapshot.lsn
    }

    #[inline]
    pub fn nblocks(&self) -> u32 {
        self.snapshot.states.len() as u32
    }

    #[inline]
    pub fn block_state(&self, blkno: BlockNo) -> BlockState {
        self.snapshot
            .states
            .get(blkno.as_usize())
            .copied()
            .unwrap_or(BlockState::Unallocated)
    }

    #[inline]
    pub const fn block_counts(&self) -> BlockStateCounts {
        self.snapshot.counts
    }

    pub fn set_canceled(&self, canceled: bool) {
        self.canceled.store(canceled, Ordering::Release);
    }
}

impl Host for StandbyView {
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
        MemPressure::Ok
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
        let idx = blkno as usize;
        if idx >= self.snapshot.states.len() {
            panic!(
                "standby on-disk UAF at LSN {}: attempted to read Unallocated block {blkno}",
                self.replay_lsn
            );
        }
        match self.snapshot.states[idx] {
            BlockState::Unallocated => {
                panic!(
                    "standby on-disk UAF at LSN {}: attempted to read Unallocated block {blkno}",
                    self.replay_lsn
                );
            }
            BlockState::Free => {
                panic!(
                    "standby on-disk UAF at LSN {}: attempted to read Free block {blkno}",
                    self.replay_lsn
                );
            }
            BlockState::AllocatedUncommitted
            | BlockState::Live { .. }
            | BlockState::Leased { .. }
            | BlockState::Quarantined { .. } => {
                dst.copy_from_slice(&self.snapshot.pages[idx]);
                Ok(())
            }
        }
    }

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        mem_hash_bytes(data, seed)
    }

    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64 {
        mem_hash_bytes(&k.to_le_bytes(), seed)
    }

    fn lz4_compress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported(
            "StandbyView does not provide LZ4 compression",
            "Use CAbiHost for compression tests.",
        ))
    }

    fn lz4_decompress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported(
            "StandbyView does not provide LZ4 decompression",
            "Use CAbiHost for decompression tests.",
        ))
    }

    fn zstd_compress(&self, _src: &[u8], _level: i32, _dst: &mut [u8]) -> Result<usize, SiftError> {
        Err(SiftError::unsupported(
            "StandbyView does not provide zstd compression",
            "Use CAbiHost for compression tests.",
        ))
    }

    fn zstd_decompress(&self, _src: &[u8], _dst: &mut [u8]) -> Result<(), SiftError> {
        Err(SiftError::unsupported(
            "StandbyView does not provide zstd decompression",
            "Use CAbiHost for decompression tests.",
        ))
    }

    fn log(&self, _level: u8, _msg: &str) {}

    fn xlog_start(&self, _rel: RelHandle) -> Result<XlogHandle, SiftError> {
        Err(SiftError::prereq(
            "cannot start WAL transaction on read-only StandbyView",
            "Perform writes on the primary ShadowDisk.",
        ))
    }
}
