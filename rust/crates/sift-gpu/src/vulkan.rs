//! Opt-in Vulkan device seat, VRAM slab allocator, double-buffered transfer
//! ring, and checked-in SPIR-V kernel catalog (`#[cfg(feature = "vulkan")]`).
//!
//! Zero `unsafe` code: host Vulkan FFI bindings plug into `VulkanDeviceOps`
//! while all lifecycle, slab budgeting, ring scheduling, and fallback logic
//! remain 100% safe Rust.

use crate::backend::{SoftwareVkBackend, VkBackend};
use crate::guc::SIFT_VK_RETRY_MS;
use crate::vk_types::{
    SIFT_VK_CACHE_MIN, SIFT_VK_SLAB_BYTES, SIFT_VK_VRAM_FIXED, SiftVkKey, VkCaps, VkJob, VkResult,
    vk_job_tables,
};

/// The 11 checked-in compute shaders from `src/agg/vk/spv.h`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SpvKernel {
    Lz4,
    Decode,
    Ungrouped,
    Dense,
    Hash,
    HtCompact,
    HtTopk,
    TopN,
    FastUngrouped,
    FastDense,
    FastHash,
}

impl SpvKernel {
    pub const ALL: [Self; 11] = [
        Self::Lz4,
        Self::Decode,
        Self::Ungrouped,
        Self::Dense,
        Self::Hash,
        Self::HtCompact,
        Self::HtTopk,
        Self::TopN,
        Self::FastUngrouped,
        Self::FastDense,
        Self::FastHash,
    ];

    /// Checked-in SPIR-V word count matching `src/agg/vk/spv.h`.
    pub const fn expected_words(self) -> usize {
        match self {
            Self::Lz4 => 2_210,
            Self::Decode => 11_838,
            Self::Ungrouped => 14_945,
            Self::Dense => 15_165,
            Self::Hash => 16_605,
            Self::HtCompact => 1_399,
            Self::HtTopk => 4_957,
            Self::TopN => 13_409,
            Self::FastUngrouped => 6_603,
            Self::FastDense => 7_145,
            Self::FastHash => 8_206,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Lz4 => "lz4",
            Self::Decode => "decode",
            Self::Ungrouped => "ungrouped",
            Self::Dense => "dense",
            Self::Hash => "hash",
            Self::HtCompact => "ht_compact",
            Self::HtTopk => "ht_topk",
            Self::TopN => "topn",
            Self::FastUngrouped => "fast_ungrouped",
            Self::FastDense => "fast_dense",
            Self::FastHash => "fast_hash",
        }
    }
}

/// 4 MiB VRAM slab descriptor managed by [`VramSlabPool`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VramSlab {
    pub slab_id: u32,
    pub capacity: u64,
    pub used: u64,
}

/// Safe VRAM slab pool enforcing `SIFT_VK_SLAB_BYTES` (4 MiB), `SIFT_VK_VRAM_FIXED`
/// (100 MiB), and `SIFT_VK_CACHE_MIN` (28 MiB) envelope limits (`agg/vk/mem.c`, `cache.c`).
#[derive(Clone, Debug)]
pub struct VramSlabPool {
    envelope_bytes: u64,
    target_cache_bytes: u64,
    slabs: Vec<VramSlab>,
}

impl VramSlabPool {
    pub fn new(envelope_bytes: u64, target_cache_bytes: u64) -> Self {
        Self {
            envelope_bytes,
            target_cache_bytes: target_cache_bytes.max(SIFT_VK_CACHE_MIN),
            slabs: Vec::new(),
        }
    }

    /// Computes dynamic cache ceiling for a job whose hash/result tables need `table_bytes`
    /// (`sift_vk_fit_cache`).
    pub fn fit_cache_for_tables(&mut self, table_bytes: u64) -> u64 {
        let avail = self
            .envelope_bytes
            .saturating_sub(SIFT_VK_VRAM_FIXED)
            .saturating_sub(table_bytes);
        let fitted = avail.min(self.target_cache_bytes).max(SIFT_VK_CACHE_MIN);
        let max_slabs = (fitted / SIFT_VK_SLAB_BYTES) as usize;
        if self.slabs.len() > max_slabs {
            self.slabs.truncate(max_slabs);
        }
        fitted
    }

    /// Allocates `bytes` from an existing slab or opens a new 4 MiB slab within `target_cache_bytes`.
    pub fn alloc(&mut self, bytes: u64) -> Option<(u32, u64)> {
        let aligned = (bytes + 63) & !63;
        if aligned > SIFT_VK_SLAB_BYTES {
            return None;
        }
        for slab in &mut self.slabs {
            if slab.used.saturating_add(aligned) <= slab.capacity {
                let off = slab.used;
                slab.used += aligned;
                return Some((slab.slab_id, off));
            }
        }
        let next_total = (self.slabs.len() as u64 + 1).saturating_mul(SIFT_VK_SLAB_BYTES);
        if next_total > self.target_cache_bytes {
            return None;
        }
        let slab_id = self.slabs.len() as u32;
        self.slabs.push(VramSlab {
            slab_id,
            capacity: SIFT_VK_SLAB_BYTES,
            used: aligned,
        });
        Some((slab_id, 0))
    }

    pub fn release_all(&mut self) {
        self.slabs.clear();
    }

    #[inline]
    pub fn slab_count(&self) -> usize {
        self.slabs.len()
    }

    #[inline]
    pub fn allocated_bytes(&self) -> u64 {
        (self.slabs.len() as u64).saturating_mul(SIFT_VK_SLAB_BYTES)
    }
}

/// Double-buffered host-to-device transfer ring (`agg/vk/run.c`).
#[derive(Clone, Debug)]
pub struct TransferRing {
    slot_bytes: usize,
    inflight: [bool; 2],
    cursor: usize,
    submissions: u64,
}

impl TransferRing {
    pub const fn new(slot_bytes: usize) -> Self {
        Self {
            slot_bytes,
            inflight: [false, false],
            cursor: 0,
            submissions: 0,
        }
    }

    pub fn acquire_next(&mut self) -> usize {
        let slot = self.cursor & 1;
        self.inflight[slot] = true;
        self.cursor = self.cursor.wrapping_add(1);
        self.submissions += 1;
        slot
    }

    pub fn complete(&mut self, slot: usize) {
        if slot < 2 {
            self.inflight[slot] = false;
        }
    }

    #[inline]
    pub const fn slot_bytes(&self) -> usize {
        self.slot_bytes
    }

    #[inline]
    pub const fn submissions(&self) -> u64 {
        self.submissions
    }
}

/// Process-local Vulkan device seat (`SiftVkSeat` in `agg/vk/seat.c`).
#[derive(Clone, Debug)]
pub struct VkDeviceSeat {
    pub device: String,
    pub software: bool,
    pub cache_bytes: u64,
    pub opens: u32,
    pub failed_ms: Option<u64>,
    pub last_err: String,
    pub slabs: VramSlabPool,
    pub ring: TransferRing,
    backend: Option<SoftwareVkBackend>,
}

impl VkDeviceSeat {
    pub fn new(envelope_bytes: u64, cache_bytes: u64) -> Self {
        Self {
            device: String::new(),
            software: false,
            cache_bytes,
            opens: 0,
            failed_ms: None,
            last_err: String::new(),
            slabs: VramSlabPool::new(envelope_bytes, cache_bytes),
            ring: TransferRing::new(4 << 20),
            backend: None,
        }
    }

    /// Follows requested device settings, reopening on change and honoring `SIFT_VK_RETRY_MS`.
    pub fn follow(&mut self, device: &str, software: bool, cache_bytes: u64, now_ms: u64) -> bool {
        let same = self.device == device && self.software == software;
        if same && self.backend.as_ref().is_some_and(VkBackend::is_usable) {
            if self.cache_bytes != cache_bytes {
                self.cache_bytes = cache_bytes;
                if let Some(b) = &mut self.backend {
                    b.cache_mut().resize_cap(cache_bytes);
                }
            }
            return true;
        }
        if same
            && self
                .failed_ms
                .is_some_and(|t| now_ms.saturating_sub(t) < SIFT_VK_RETRY_MS)
        {
            return false;
        }
        self.device = device.to_owned();
        self.software = software;
        self.cache_bytes = cache_bytes;
        self.opens += 1;
        self.failed_ms = None;
        self.last_err.clear();
        self.backend = Some(SoftwareVkBackend::new(cache_bytes));
        true
    }

    pub fn release_idle(&mut self, drop_cache: bool) {
        self.slabs.release_all();
        if drop_cache && let Some(b) = &mut self.backend {
            b.cache_mut().clear();
        }
    }

    pub fn close(&mut self) {
        self.backend = None;
        self.slabs.release_all();
    }
}

impl VkBackend for VkDeviceSeat {
    fn caps(&self) -> &VkCaps {
        match &self.backend {
            Some(b) => b.caps(),
            None => {
                static EMPTY: std::sync::LazyLock<VkCaps> =
                    std::sync::LazyLock::new(VkCaps::default);
                &EMPTY
            }
        }
    }

    fn is_usable(&self) -> bool {
        self.backend.as_ref().is_some_and(VkBackend::is_usable)
    }

    fn resident_batch(&self, keys: &[SiftVkKey], out: &mut [bool]) -> u32 {
        self.backend
            .as_ref()
            .map_or(0, |b| b.resident_batch(keys, out))
    }

    fn run_job(&mut self, job: &VkJob) -> VkResult {
        let tables = job.tables.max(vk_job_tables(job));
        let fitted = self.slabs.fit_cache_for_tables(tables);
        let slot = self.ring.acquire_next();
        let res = match &mut self.backend {
            Some(b) => {
                b.cache_mut().resize_cap(fitted);
                b.run_job(job)
            }
            None => VkResult {
                status: crate::vk_types::VkStatus::Lost,
                ..VkResult::default()
            },
        };
        self.ring.complete(slot);
        res
    }
}
