//! The memory of the device that outlives a job: the decoded chunks, and the tables of their descriptors.
use crate::driver::{Buffer, Device, Place, piece};
use crate::ledger::{Charge, Ledger};
use sift_gpu::chunk_cache::{ChunkCache, slabs_for};
use sift_gpu::job::{Fault, Job, JobSpec};
use sift_gpu::vk_consts::{
    MIN_SLABS, SIFT_VK_AK_SUM_F, SIFT_VK_DENSE, SIFT_VK_FIN_GROUPS, SIFT_VK_FIN_TOPK, SIFT_VK_HASH, SIFT_VK_UNGROUPED,
    SLAB_BYTES, SLAB_WORDS, TAB_BYTES_MAX, TAB_MAX,
};
use sift_gpu::vk_types::SiftVkTabKey;

/// The words of a descriptor.
pub const DESCRIPTOR: usize = 8;
/// The bytes of the descriptors of a job.
pub const fn table_bytes(granules: usize, columns: u32) -> u64 {
    granules as u64 * columns as u64 * DESCRIPTOR as u64 * 4
}
/// The descriptors of a whole job, which stay right while none of its chunks leaves.
#[derive(Debug)]
pub struct Table {
    key: SiftVkTabKey,
    granules: usize,
    columns: u32,
    pub buffer: Buffer,
    /// The slabs of its chunks, and how often each had been emptied.
    slabs: Vec<(u32, u64)>,
    used: u64,
}
#[derive(Debug)]
pub struct Arena {
    pub buffer: Buffer,
    pub chunks: ChunkCache,
    pub tables: Vec<Table>,
    clock: u64,
    charge: Charge,
}
impl Arena {
    pub fn open(device: &Device, ledger: &Ledger, envelope: u64, bytes: u64) -> Result<Self, Fault> {
        let adapter = device.adapter();
        let bytes = bytes.min(adapter.free_bytes() / 4 * 3);
        let mut slabs = slabs_for(adapter.properties.limits.maxStorageBufferRange, envelope, bytes);
        while slabs >= MIN_SLABS {
            if let Ok(buffer) = device.buffer(u64::from(slabs) * SLAB_BYTES, Place::Device, ledger) {
                let (chunks, tables) = (ChunkCache::new(slabs), Vec::new());
                let charge = ledger.charge(chunks.host_bytes());
                return Ok(Self { buffer, chunks, tables, clock: 0, charge });
            }
            slabs /= 2;
        }
        Err(Fault::failed(format!("\"{}\" has no room for a cache of {} MiB", adapter.name(), bytes >> 20)))
    }
    /// The bytes of the host that the cache takes, counted anew.
    pub fn count_host_bytes(&mut self) {
        self.charge.resize(self.chunks.host_bytes());
    }
    /// Takes `buffer`, which holds what the first slabs of the old one did.
    pub fn replace(&mut self, buffer: Buffer) {
        self.chunks.resize((buffer.bytes() / SLAB_BYTES) as u32);
        self.buffer = buffer;
        self.drop_stale_tables();
    }
    pub fn pieces(&self, slabs: u32) -> Vec<crate::sys::VkBufferCopy> {
        let bytes = |words: u32| u64::from(words) * 4;
        self.chunks.used(slabs).map(|(at, words)| piece(bytes(at), bytes(at), bytes(words))).collect()
    }
    fn is_right(chunks: &ChunkCache, table: &Table) -> bool {
        table.slabs.iter().all(|&(slab, generation)| chunks.generation(slab) == Some(generation))
    }
    pub fn drop_stale_tables(&mut self) {
        let chunks = &self.chunks;
        self.tables.retain(|table| Self::is_right(chunks, table));
    }
    /// The table of a job, when it is here.
    pub fn find_table(&mut self, job: &Job<'_>) -> Option<usize> {
        let (key, shape) = (job.spec.tab, (job.granules.len(), job.spec.ncols));
        if key.rel == 0 {
            return None;
        }
        let chunks = &self.chunks;
        let at = self.tables.iter().position(|table| {
            table.key == key && (table.granules, table.columns) == shape && Self::is_right(chunks, table)
        })?;
        self.clock += 1;
        self.tables[at].used = self.clock;
        Some(at)
    }
    pub fn touch_table(&mut self, at: usize) {
        self.tables[at].slabs.iter().for_each(|&(slab, _)| self.chunks.touch(slab as usize));
    }
    /// Drops the tables that a new one with this key replaces or needs the room of.
    pub fn make_table_room(&mut self, key: &SiftVkTabKey, bytes: u64) {
        self.drop_stale_tables();
        self.tables.retain(|table| table.key != *key);
        while self.tables.len() >= TAB_MAX || self.held_by_tables() + bytes > TAB_BYTES_MAX {
            let Some(oldest) = (0..self.tables.len()).min_by_key(|&i| self.tables[i].used) else {
                return;
            };
            self.tables.swap_remove(oldest);
        }
    }
    fn held_by_tables(&self) -> u64 {
        self.tables.iter().map(|table| table.buffer.bytes()).sum()
    }
    /// Keeps `buffer`, which holds the descriptors `rows` of a job.
    pub fn add_table(&mut self, job: &Job<'_>, rows: &[u32], buffer: Buffer) {
        let mut slabs: Vec<u32> = rows
            .chunks_exact(DESCRIPTOR)
            .filter(|descriptor| descriptor[5] != 0)
            .map(|descriptor| descriptor[0] / SLAB_WORDS)
            .collect();
        slabs.sort_unstable();
        slabs.dedup();
        let slabs = slabs.into_iter().filter_map(|slab| Some((slab, self.chunks.generation(slab)?))).collect();
        self.clock += 1;
        self.tables.push(Table {
            key: job.spec.tab,
            granules: job.granules.len(),
            columns: job.spec.ncols,
            buffer,
            slabs,
            used: self.clock,
        });
    }
}

/// Whether no sum of floats of the groups in `accs` left the finite numbers, which PostgreSQL reports as an error.
pub fn sums_are_finite(spec: &JobSpec, group_words: u32, accs: &[i64]) -> bool {
    let (first, stride) = match (spec.mode, spec.finish) {
        (SIFT_VK_UNGROUPED | SIFT_VK_DENSE, _) => (1, 1 + 3 * spec.naggs),
        (SIFT_VK_HASH, SIFT_VK_FIN_GROUPS | SIFT_VK_FIN_TOPK) => (spec.nkeys + 2, group_words),
        _ => return true,
    };
    let sums: Vec<usize> = (0..spec.naggs as usize)
        .filter(|&i| spec.agg[i].kind == SIFT_VK_AK_SUM_F)
        .map(|i| first as usize + 3 * i)
        .collect();
    let is_finite = |sum: i64| f64::from_bits(sum as u64).is_finite();
    sums.is_empty() || accs.chunks_exact(stride as usize).all(|group| sums.iter().all(|&at| is_finite(group[at])))
}
