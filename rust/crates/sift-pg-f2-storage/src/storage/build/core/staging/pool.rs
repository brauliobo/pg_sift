//! The slices of a build that wait for the merge: in memory while the pool has room, then in temporary files.

use core::ffi::c_void;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use sift_abi::HostMemCtx;
use sift_abi::bytes::{put_u32_at, put_u64_at, u32_at, u64_at};
use sift_alloc::{Budget, BudgetVec, Full, SharedBudget, Source};
use sift_f2_l0::stage::{Claims, SliceSize, claim_order};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::budget::backend_budget;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;

use super::counts::{Count, StageCounts};
use super::file::{FilePos, SharedFiles, SpillName, StageFile};
use crate::f2::storage::common::corrupt_err;

/// Shared memory that the workers of a build take slices from.
#[derive(Copy, Clone, Debug)]
pub struct SharedArea(*mut pg::dsa_area);

impl SharedArea {
    /// # Safety
    /// `area` must stay attached while this value is in use, and no worker may read a chunk that another one writes.
    pub const unsafe fn new(area: *mut pg::dsa_area) -> Self {
        Self(area)
    }

    pub const fn as_ptr(self) -> *mut pg::dsa_area {
        self.0
    }

    /// # Safety
    /// Nobody in this backend may use the area any more.
    pub unsafe fn detach(self) {
        // SAFETY: the caller promises it.
        unsafe { pg::dsa_detach(self.0) };
    }

    /// Copies `parts` one after the other into a new chunk, or returns `None` when the server has no room.
    pub fn hold(self, parts: &[&[u8]]) -> Result<Option<u64>, SiftError> {
        let bytes = parts.iter().map(|part| part.len()).sum();
        // SAFETY: the area is attached.
        let chunk = guard(|| unsafe { pg::dsa_allocate_extended(self.0, bytes, pg::DSA_ALLOC_NO_OOM) })?;
        if chunk == 0 {
            return Ok(None);
        }
        // SAFETY: the chunk is new and has as many bytes as the parts.
        unsafe {
            let mut to = guard(|| pg::dsa_get_address(self.0, chunk))?.cast::<u8>();
            for part in parts {
                to.copy_from_nonoverlapping(part.as_ptr(), part.len());
                to = to.add(part.len());
            }
        }
        Ok(Some(chunk))
    }

    /// Copies `bytes` into a new chunk, for which there must be room.
    pub fn keep(self, bytes: &[u8]) -> Result<u64, SiftError> {
        self.hold(&[bytes])?.ok_or_else(|| Full { needed: bytes.len(), free: 0 }.into())
    }

    /// A new chunk of `bytes` bytes, whose contents are not set.
    pub fn reserve(self, bytes: usize) -> Result<u64, SiftError> {
        // SAFETY: the area is attached.
        Ok(guard(|| unsafe { pg::dsa_allocate_extended(self.0, bytes, 0) })?)
    }

    /// Where a chunk is in this backend.
    ///
    /// # Safety
    /// `chunk` must come from this area.
    pub unsafe fn address(self, chunk: u64) -> Result<*mut c_void, SiftError> {
        // SAFETY: the caller promises it.
        Ok(guard(|| unsafe { pg::dsa_get_address(self.0, chunk) })?)
    }

    /// # Safety
    /// As for [`Self::bytes`], and nobody else may use the chunk while its bytes are borrowed.
    pub unsafe fn bytes_mut<'a>(self, chunk: u64, len: usize) -> Result<&'a mut [u8], SiftError> {
        // SAFETY: the caller promises it.
        unsafe { Ok(opt_slice_mut(self.address(chunk)?.cast(), len)) }
    }

    /// # Safety
    /// `chunk` must come from this area, hold at least `len` bytes and not be freed while they are borrowed.
    pub unsafe fn bytes<'a>(self, chunk: u64, len: usize) -> Result<&'a [u8], SiftError> {
        // SAFETY: the caller promises it.
        unsafe { Ok(opt_slice(self.address(chunk)?.cast(), len)) }
    }

    /// # Safety
    /// `chunk` must come from this area, and nobody may use it any more.
    pub unsafe fn free(self, chunk: u64) -> Result<(), SiftError> {
        // SAFETY: the caller promises it.
        guard(|| unsafe { pg::dsa_free(self.0, chunk) })?;
        Ok(())
    }
}

/// What a worker leaves for the others when it has scanned its rows, before they wait for it.
#[repr(C)]
#[derive(Debug, Default)]
pub struct StageSlot {
    heads: AtomicU64,
    has_files: AtomicBool,
    pub summary: AtomicU64,
    pub summary_bytes: AtomicUsize,
}

/// What the workers of a build share while they stage rows.
#[derive(Copy, Clone, Debug)]
pub struct SharedStage<'r> {
    pub area: SharedArea,
    pub files: SharedFiles,
    pub pool: &'r SharedBudget,
    /// A slot for each worker.
    pub slots: &'r [StageSlot],
    pub worker: usize,
}

/// The sizes of the slice of a run, and of the slice of its keys behind it.
#[derive(Copy, Clone, Debug, Default)]
pub struct SliceSizes {
    pub rows: u32,
    pub dels: u32,
    pub raw: u32,
    pub packed: u32,
    pub key_raw: u32,
    pub key_packed: u32,
}

/// A link to the slice before, and its sizes.
const POOL_NODE_HEAD: usize = 8 + 24;
/// The same behind a slice in a file, with the place where that slice starts.
const FILE_TAIL: usize = POOL_NODE_HEAD + 8;

impl SliceSizes {
    const fn bytes(self) -> usize {
        self.packed as usize + self.key_packed as usize
    }

    fn put(self, to: &mut [u8]) {
        let sizes = [self.rows, self.dels, self.raw, self.packed, self.key_raw, self.key_packed];
        sizes.into_iter().enumerate().for_each(|(at, size)| put_u32_at(to, at * 4, size));
    }

    fn take(from: &[u8]) -> Self {
        let at = |at: usize| u32_at(from, at * 4);
        Self { rows: at(0), dels: at(1), raw: at(2), packed: at(3), key_raw: at(4), key_packed: at(5) }
    }
}

/// The slices of a part that one worker staged, the last ones first.
#[derive(Copy, Clone, Debug, Default)]
struct PartSlices {
    in_memory: u64,
    held: u64,
    in_file: u64,
    spilled: u64,
    weight: u64,
}

const SLICES_BYTES: usize = 5 * 8;

impl PartSlices {
    fn put(&self, to: &mut [u8]) {
        let fields = [self.in_memory, self.held, self.in_file, self.spilled, self.weight];
        fields.into_iter().enumerate().for_each(|(at, field)| put_u64_at(to, at * 8, field));
    }

    fn take(from: &[u8]) -> Self {
        let at = |at: usize| u64_at(from, at * 8);
        Self { in_memory: at(0), held: at(1), in_file: at(2), spilled: at(3), weight: at(4) }
    }
}

/// Where a slice lies.
#[derive(Copy, Clone, Debug)]
pub enum Place {
    Memory { node: u64, from: usize, to: usize },
    Spilled { name: SpillName, at: FilePos },
    Reduced { file: usize, at: FilePos },
}

/// A sorted slice of a part.
#[derive(Copy, Clone, Debug)]
pub struct StagedRun {
    pub place: Place,
    pub size: SliceSize,
    pub packed: usize,
}

impl StagedRun {
    /// The slice of all columns of a run at `place`, or the one of its keys.
    fn of(stored: SliceSizes, mut place: Place, of_keys: bool) -> Self {
        let (packed, keys) = (stored.packed as usize, stored.key_packed as usize);
        if let Place::Memory { from, to, .. } = &mut place {
            (*from, *to) = if of_keys { (*from + packed, *from + packed + keys) } else { (*from, *from + packed) };
        } else if let (Place::Spilled { at, .. }, true) = (&mut place, of_keys) {
            *at = at.plus(packed);
        }
        let raw = if of_keys { stored.key_raw } else { stored.raw };
        let size = SliceSize { rows: stored.rows as usize, dels: stored.dels as usize, raw: raw as usize };
        Self { place, size, packed }
    }
}

/// Memory for slices, in which each has a link.
#[derive(Debug)]
enum Memory {
    Own { nodes: Vec<Option<BudgetVec<u8>>>, free: Vec<u64>, budget: Budget },
    Shared(SharedArea),
}

/// The files with the slices that this worker spilled, one for each bucket of parts.
#[derive(Debug)]
struct Spills<'r> {
    files: Vec<Option<StageFile>>,
    slices: u64,
    cx: &'r HostMemCtx,
    shared: Option<(SharedFiles, usize)>,
    counts: StageCounts<'r>,
}

impl<'r> Spills<'r> {
    const fn bucket_of(&self, part: usize) -> usize {
        part % self.files.len()
    }

    fn file(&mut self, bucket: usize) -> Result<&mut StageFile, SiftError> {
        let slot = &mut self.files[bucket];
        match slot {
            Some(file) => Ok(file),
            None => {
                let shared = self.shared.map(|(set, worker)| (set, SpillName { bucket, worker }));
                // SAFETY: `SlicePool::new` was promised that the context and the set outlive the pool.
                let file = unsafe { StageFile::create(self.cx, shared)? };
                self.counts.add(Count::Files, 1);
                Ok(slot.insert(file))
            }
        }
    }

    fn append(&mut self, part: usize, head: &mut PartSlices, stored: SliceSizes, data: &[u8]) -> Result<(), SiftError> {
        let bucket = self.bucket_of(part);
        let file = self.file(bucket)?;
        (crate::host::bindings().crt.sift_progress_spill)(true);
        let end = write_slice(file, head.in_file, stored, data);
        (crate::host::bindings().crt.sift_progress_spill)(false);
        (head.in_file, head.spilled) = (end?.pack(), head.spilled + 1);
        self.slices += 1;
        self.counts.add(Count::Bytes, data.len() + FILE_TAIL);
        self.counts.add(Count::Slices, 1);
        self.counts.add(Count::KeyBytes, stored.key_packed as usize);
        Ok(())
    }
}

/// Writes the slices of a run and behind them the link to the run `before`, whose place it returns.
fn write_slice(file: &mut StageFile, before: u64, stored: SliceSizes, data: &[u8]) -> Result<FilePos, SiftError> {
    let mut tail = [0; FILE_TAIL];
    put_u64_at(&mut tail, 0, before);
    stored.put(&mut tail[8..]);
    put_u64_at(&mut tail, POOL_NODE_HEAD, file.pos().pack());
    file.write(data)?;
    let end = file.pos();
    file.write(&tail)?;
    Ok(end)
}

/// Keeps the slices of all parts of a build.
#[derive(Debug)]
pub struct SlicePool<'r> {
    heads: BudgetVec<PartSlices>,
    memory: Memory,
    limit: usize,
    held: usize,
    spills: Spills<'r>,
    shared: Option<SharedStage<'r>>,
    counts: StageCounts<'r>,
    build_budget: usize,
    budget: Budget,
}

/// How large a pool gets, and over how many files its parts spill.
#[derive(Copy, Clone, Debug)]
pub struct PoolShape {
    pub parts: usize,
    pub buckets: usize,
    pub limit: usize,
    /// The memory of the whole build, which it reports.
    pub build_budget: usize,
}

impl<'r> SlicePool<'r> {
    /// # Safety
    /// `cx` must live as long as the pool, and what is `shared` must stay attached for that long.
    pub unsafe fn new(
        shape: PoolShape,
        shared: Option<SharedStage<'r>>,
        cx: &'r HostMemCtx,
        counts: StageCounts<'r>,
    ) -> Result<Self, SiftError> {
        let budget = backend_budget(usize::MAX, 0)?;
        let memory = match &shared {
            Some(shared) => Memory::Shared(shared.area),
            None => Memory::Own { nodes: Vec::new(), free: Vec::new(), budget: backend_budget(shape.limit, 0)? },
        };
        let mut heads = BudgetVec::new(&budget)?;
        heads.resize(shape.parts, PartSlices::default())?;
        let files = (0..shape.buckets).map(|_| None).collect();
        let set = shared.as_ref().map(|shared| (shared.files, shared.worker));
        let spills = Spills { files, slices: 0, cx, shared: set, counts };
        let (limit, build_budget) = (shape.limit, shape.build_budget);
        Ok(Self { heads, memory, limit, held: 0, spills, shared, counts, build_budget, budget })
    }

    pub fn parts(&self) -> usize {
        self.heads.len()
    }

    pub const fn counts(&self) -> StageCounts<'r> {
        self.counts
    }

    pub const fn shared(&self) -> Option<&SharedStage<'r>> {
        self.shared.as_ref()
    }

    /// Keeps the slices `data` of a run of `part`. When the pool is full, those of the largest part go to a file.
    pub fn store(&mut self, part: usize, stored: SliceSizes, data: &[u8]) -> Result<(), SiftError> {
        self.heads[part].weight += u64::from(stored.packed);
        let bytes = POOL_NODE_HEAD + data.len();
        while bytes <= self.limit {
            let head = self.heads[part];
            let mut front = [0; POOL_NODE_HEAD];
            put_u64_at(&mut front, 0, head.in_memory);
            stored.put(&mut front[8..]);
            if let Some(node) = self.hold(&front, data)? {
                self.heads[part] = PartSlices { in_memory: node, held: head.held + bytes as u64, ..head };
                return Ok(());
            }
            if !self.evict(bytes)? {
                break;
            }
        }
        self.spills.append(part, &mut self.heads[part], stored, data)?;
        self.report();
        Ok(())
    }

    fn hold(&mut self, front: &[u8], data: &[u8]) -> Result<Option<u64>, SiftError> {
        let bytes = front.len() + data.len();
        let node = match (&mut self.memory, &self.shared) {
            (Memory::Own { nodes, free, budget }, _) => match own_node(budget, front, data) {
                Err(Full { .. }) => return Ok(None),
                Ok(node) => {
                    let at = free.pop().unwrap_or(nodes.len() as u64);
                    if at as usize == nodes.len() {
                        nodes.push(None);
                    }
                    nodes[at as usize] = Some(node);
                    at
                }
            },
            (Memory::Shared(area), Some(SharedStage { pool, .. })) => {
                if pool.take(bytes).is_err() {
                    return Ok(None);
                }
                let Some(node) = area.hold(&[front, data])? else {
                    pool.give(bytes);
                    return Ok(None);
                };
                node
            }
            (Memory::Shared(_), None) => return Ok(None),
        };
        self.held += bytes;
        self.counts.held(bytes as i64);
        Ok(Some(node))
    }

    fn free(&mut self, node: u64, bytes: usize) -> Result<(), SiftError> {
        match &mut self.memory {
            Memory::Own { nodes, free, .. } => {
                nodes[node as usize] = None;
                free.push(node);
            }
            // SAFETY: the slice of the node is spilled or read to its end.
            Memory::Shared(area) => unsafe { area.free(node)? },
        }
        if let Some(shared) = &self.shared {
            shared.pool.give(bytes);
        }
        self.held = self.held.saturating_sub(bytes);
        self.counts.held(-(bytes as i64));
        Ok(())
    }

    /// Moves slices of the part that holds the most memory to its file until `need` bytes are free, and returns whether
    /// there was one.
    fn evict(&mut self, need: usize) -> Result<bool, SiftError> {
        let largest = self.heads.iter().enumerate().rev().max_by_key(|(_, head)| head.held);
        let Some((part, _)) = largest.filter(|(_, head)| head.held > 0) else {
            return Ok(false);
        };
        self.counts.add(Count::Evictions, 1);
        let mut freed = 0;
        while self.heads[part].held > 0 && freed < need {
            let node = self.heads[part].in_memory;
            let (next, stored) = self.memory.front(node)?;
            let bytes = POOL_NODE_HEAD + stored.bytes();
            let head = &mut self.heads[part];
            self.spills.append(part, head, stored, &self.memory.bytes(node, bytes)?[POOL_NODE_HEAD..])?;
            (head.in_memory, head.held) = (next, head.held - bytes as u64);
            self.free(node, bytes)?;
            self.report();
            freed += bytes;
        }
        Ok(true)
    }

    fn report(&self) {
        (crate::host::bindings().crt.sift_progress_build_mem)(
            self.held as u64,
            self.build_budget as u64,
            self.spills.slices,
        );
    }

    /// Ends the scan of this worker: the others can read its slices once they have waited for it.
    pub fn share(&mut self) -> Result<(), SiftError> {
        let Some(shared) = &self.shared else {
            return Ok(());
        };
        let slot = &shared.slots[shared.worker];
        let mut heads = BudgetVec::new(&self.budget)?;
        heads.resize(self.heads.len() * SLICES_BYTES, 0)?;
        self.heads.iter().zip(heads.chunks_exact_mut(SLICES_BYTES)).for_each(|(head, to)| head.put(to));
        slot.heads.store(shared.area.keep(&heads)?, Ordering::Release);
        for file in self.spills.files.iter_mut().filter_map(Option::take) {
            file.share()?;
            slot.has_files.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn workers(&self) -> usize {
        self.shared.as_ref().map_or(1, |shared| shared.slots.len())
    }

    /// The slices of `part` that `worker` staged, if it staged any rows.
    fn head(&self, worker: usize, part: usize) -> Result<Option<PartSlices>, SiftError> {
        let Some(shared) = self.shared.as_ref().filter(|shared| shared.worker != worker) else {
            return Ok(Some(self.heads[part]));
        };
        let chunk = shared.slots[worker].heads.load(Ordering::Acquire);
        if chunk == 0 {
            return Ok(None);
        }
        // SAFETY: `share` left a head for each part there, and the heads stay for as long as the area.
        let heads = unsafe { shared.area.bytes(chunk, self.heads.len() * SLICES_BYTES)? };
        Ok(Some(PartSlices::take(&heads[part * SLICES_BYTES..])))
    }

    /// The order in which to merge the parts.
    pub fn claims(&self) -> Result<Claims, SiftError> {
        let mut weights = vec![0; self.heads.len()];
        for worker in 0..self.workers() {
            for (part, weight) in weights.iter_mut().enumerate() {
                let Some(head) = self.head(worker, part)? else { break };
                *weight += head.weight;
            }
        }
        Ok(claim_order(&weights, self.spills.files.len()))
    }

    pub const fn bucket_of(&self, part: usize) -> usize {
        self.spills.bucket_of(part)
    }

    /// Drops the files of a bucket whose parts are all merged.
    pub fn drop_bucket(&mut self, bucket: usize) -> Result<(), SiftError> {
        self.spills.files[bucket].take().map_or(Ok(()), StageFile::close)?;
        let Some(shared) = &self.shared else {
            return Ok(());
        };
        let spilled = shared.slots.iter().enumerate().filter(|(_, slot)| slot.has_files.load(Ordering::Acquire));
        spilled.map(|(worker, _)| worker).try_for_each(|worker| shared.files.delete(SpillName { bucket, worker }))
    }

    /// Reads bytes at `at` of the node of a slice.
    pub fn read_node(&self, node: u64, at: Range<usize>, to: &mut [u8]) -> Result<usize, SiftError> {
        let count = to.len().min(at.len());
        to[..count].copy_from_slice(&self.memory.bytes(node, at.end)?[at.start..at.start + count]);
        Ok(count)
    }

    /// Frees the memory of a run that is merged.
    pub fn release(&mut self, run: &StagedRun) -> Result<(), SiftError> {
        match run.place {
            Place::Memory { node, .. } => {
                let (_, stored) = self.memory.front(node)?;
                self.free(node, POOL_NODE_HEAD + stored.bytes())
            }
            _ => Ok(()),
        }
    }

    /// The file `name`, opened for reading, or `None` when this backend keeps it open as its own.
    pub fn spill_file(&mut self, name: SpillName) -> Result<Option<StageFile>, SiftError> {
        let Some(shared) = &self.shared else {
            return Ok(None);
        };
        // SAFETY: `new` was promised that the context and the files outlive the pool.
        unsafe { StageFile::open(self.spills.cx, shared.files, name).map(Some) }
    }

    /// The file of `bucket` that this backend wrote and keeps open.
    pub fn own_file(&mut self, bucket: usize) -> Result<&mut StageFile, SiftError> {
        self.spills.files[bucket].as_mut().ok_or_else(|| corrupt_err("sift: staged build spill truncated"))
    }

    pub const fn context(&self) -> &'r HostMemCtx {
        self.spills.cx
    }
}

fn own_node(budget: &Budget, front: &[u8], data: &[u8]) -> Result<BudgetVec<u8>, Full> {
    let mut node = BudgetVec::new(budget)?;
    node.reserve_exact(front.len() + data.len())?;
    node.extend_from_slice(front)?;
    node.extend_from_slice(data)?;
    Ok(node)
}

/// A walk over the slices of a part: worker by worker, those in memory first, and of each the last ones first.
#[derive(Debug)]
pub struct RunWalk {
    part: usize,
    of_keys: bool,
    worker: usize,
    head: PartSlices,
    file: Option<StageFile>,
}

impl RunWalk {
    pub fn new(part: usize, of_keys: bool) -> Self {
        Self { part, of_keys, worker: 0, head: PartSlices::default(), file: None }
    }

    /// Ends a walk that did not go on to the end.
    pub fn close(&mut self) -> Result<(), SiftError> {
        self.file.take().map_or(Ok(()), StageFile::close)
    }

    pub fn next(&mut self, pool: &mut SlicePool<'_>) -> Result<Option<StagedRun>, SiftError> {
        while self.head.held == 0 && self.head.spilled == 0 {
            self.close()?;
            if self.worker == pool.workers() {
                return Ok(None);
            }
            self.head = pool.head(self.worker, self.part)?.unwrap_or_default();
            self.worker += 1;
        }
        if self.head.held > 0 {
            let node = self.head.in_memory;
            let (next, stored) = pool.memory.front(node)?;
            let place = Place::Memory { node, from: POOL_NODE_HEAD, to: POOL_NODE_HEAD };
            (self.head.in_memory, self.head.held) = (next, self.head.held - (POOL_NODE_HEAD + stored.bytes()) as u64);
            return Ok(Some(StagedRun::of(stored, place, self.of_keys)));
        }
        let name = SpillName { bucket: pool.bucket_of(self.part), worker: self.worker - 1 };
        if self.file.is_none() {
            self.file = pool.spill_file(name)?;
        }
        let mut tail = [0; FILE_TAIL];
        let file = match &mut self.file {
            Some(file) => file,
            None => pool.own_file(name.bucket)?,
        };
        if file.read(FilePos::unpack(self.head.in_file), &mut tail)? < FILE_TAIL {
            return Err(corrupt_err("sift: staged build spill truncated"));
        }
        (self.head.in_file, self.head.spilled) = (u64_at(&tail, 0), self.head.spilled - 1);
        let place = Place::Spilled { name, at: FilePos::unpack(u64_at(&tail, POOL_NODE_HEAD)) };
        Ok(Some(StagedRun::of(SliceSizes::take(&tail[8..]), place, self.of_keys)))
    }
}

impl Memory {
    fn bytes(&self, node: u64, len: usize) -> Result<&[u8], SiftError> {
        match self {
            Self::Own { nodes, .. } => {
                nodes[node as usize].as_deref().ok_or_else(|| corrupt_err("sift: staged build spill truncated"))
            }
            // SAFETY: the heads of the pool name nodes that are not freed yet, and a node is freed by whoever has read it.
            Self::Shared(area) => unsafe { area.bytes(node, len) },
        }
    }

    /// The link of a node to the next one, and the sizes of its slices.
    fn front(&self, node: u64) -> Result<(u64, SliceSizes), SiftError> {
        let front = self.bytes(node, POOL_NODE_HEAD)?;
        Ok((u64_at(front, 0), SliceSizes::take(&front[8..])))
    }
}
