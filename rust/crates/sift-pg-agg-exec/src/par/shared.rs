use crate::abi::par::{
    CSiftAggParDsmHdr, CSiftParCoord, CSiftRadixChunk, SAGG_P_ROWS, SIFT_RADIX_CHUNK_SIZE, SIFT_RADIX_PAYLOAD,
};
use crate::abi::pg_leaves::{fast_lock_acquire, fast_lock_release};
use crate::scan::stats::CSiftAggParWorkerStats;
use core::ffi::{c_char, c_void};
use core::marker::PhantomData;
use core::ops::Deref;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_agg_exec::par::chunk_pool::{ChunkPool, NO_CHUNK, head_chunk, head_word, reserve};
use sift_pg_base::guard::opt_slice;
use sift_pg_core::sys::runtime::shm_morsel::morsel_queue;
use sift_pg_sys::pg::{Barrier, FileSet};
use sift_shm::morsel::{MorselHead, MorselQueue};

/// A record of a shared segment and the areas laid out behind it. Participants hold it at the same
/// time, so it only lends `&T`; the fields that change while they do are atomics or `SharedBytes`.
#[repr(transparent)]
#[derive(Debug)]
pub struct Shared<'a, T> {
    ptr: NonNull<T>,
    life: PhantomData<&'a T>,
}
impl<T> Clone for Shared<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Shared<'_, T> {}
impl<T> Deref for Shared<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        unsafe { self.ptr.as_ref() }
    }
}
pub type ParHdr<'a> = Shared<'a, CSiftAggParDsmHdr>;
pub type ParCoord<'a> = Shared<'a, CSiftParCoord>;

impl<'a, T> Shared<'a, T> {
    /// # Safety
    /// `ptr` is a record that `sift_agg_par_dsm_init` or `sift_par_coord_init` laid out, its
    /// segment stays mapped for `'a`, and nobody holds a `&mut` to it.
    #[inline]
    pub unsafe fn from_raw(ptr: *mut T) -> Self {
        Self { ptr: unsafe { NonNull::new_unchecked(ptr) }, life: PhantomData }
    }
    #[inline]
    pub fn as_ptr(self) -> *mut T {
        self.ptr.as_ptr()
    }
    #[inline]
    fn get(self) -> &'a T {
        unsafe { self.ptr.as_ref() }
    }
    #[inline]
    pub(super) fn area<U>(self, off: usize) -> *mut U {
        self.as_ptr().wrapping_byte_add(off).cast()
    }
}
#[repr(C, align(128))]
#[derive(Debug)]
pub struct DistTotal(pub AtomicU64);

impl<'a> ParHdr<'a> {
    /// The coordinator of the radix exchange, which a plain row scan does not have.
    #[inline]
    pub fn coord(self) -> Option<ParCoord<'a>> {
        (u32::from(self.strategy) != SAGG_P_ROWS).then(|| unsafe { Shared::from_raw(self.area(self.coord_off)) })
    }
    #[inline]
    pub fn morsels(self) -> MorselQueue<'a> {
        unsafe { morsel_queue(self.area::<MorselHead>(self.morsel_off)) }
    }
    #[inline]
    pub fn barrier(self) -> *mut Barrier {
        self.get().phase_barrier.as_ptr().cast()
    }
    #[inline]
    pub fn budget(self) -> *mut c_void {
        self.area(core::mem::offset_of!(CSiftAggParDsmHdr, mem_budget))
    }
    #[inline]
    pub fn stats(self, pid: u32) -> *mut CSiftAggParWorkerStats {
        self.area::<CSiftAggParWorkerStats>(self.stats_off).wrapping_add(pid as usize)
    }
    #[inline]
    pub fn dist_totals(self) -> &'a [DistTotal] {
        unsafe { opt_slice(self.area(self.dist_off), self.n_dist as usize) }
    }
    #[inline]
    pub fn plain_slot(self, pid: u32) -> *mut u8 {
        self.area(self.plain_off + (pid as usize) * (self.plain_slot_bytes as usize))
    }
    #[inline]
    pub fn part_ref(self, part: u32) -> *mut u8 {
        self.area(self.parts_off + (part as usize) * self.part_ref_bytes)
    }
    #[inline]
    pub fn staged_starts(self) -> *mut u64 {
        self.area(self.staged_dead_off)
    }
    #[inline]
    pub fn lookup(self) -> *mut c_char {
        self.area(self.lookup_off)
    }
    #[inline]
    pub fn is_aborted(self) -> bool {
        self.aborted.load(Ordering::Acquire) != 0
    }
    #[inline]
    pub fn abort(self) {
        self.aborted.store(1, Ordering::Release);
    }
}

impl<'a> ParCoord<'a> {
    #[inline]
    pub fn morsels(self) -> MorselQueue<'a> {
        unsafe { morsel_queue(self.morsel_head()) }
    }
    #[inline]
    pub fn morsel_head(self) -> *mut MorselHead {
        self.area(self.morsel_off)
    }
    #[inline]
    pub fn queue(self, worker: u32) -> *mut u8 {
        self.area(self.mq_off + (worker as usize) * self.mq_size)
    }
    #[inline]
    pub fn barrier(self) -> *mut Barrier {
        self.get().phase_barrier.as_ptr().cast()
    }
    #[inline]
    pub fn files(self) -> *mut FileSet {
        self.get().spill_files.as_ptr().cast()
    }
    #[inline]
    pub fn chunk(self, idx: u32) -> Option<Chunk<'a>> {
        (idx < self.max_chunks).then(|| {
            let hdr = self.area::<CSiftRadixChunk>(self.chunk_pool_off + (idx as usize) * SIFT_RADIX_CHUNK_SIZE);
            Chunk { hdr: unsafe { &*hdr }, payload: hdr.wrapping_add(1).cast() }
        })
    }
    pub fn next_part(self) -> Option<u32> {
        let part = self.next_part.fetch_add(1, Ordering::AcqRel);
        (part < self.n_parts).then_some(part)
    }
    pub fn parts_spilled(self) -> u32 {
        let parts = &self.parts[..self.n_parts as usize];
        parts.iter().map(|p| u32::from(p.spilled.load(Ordering::Relaxed) != 0)).sum()
    }
}

/// One chunk of the pool: its shared header and the payload the writers fill piece by piece.
#[derive(Copy, Clone, Debug)]
pub struct Chunk<'a> {
    hdr: &'a CSiftRadixChunk,
    payload: *mut u8,
}
impl<'a> Chunk<'a> {
    /// The next chunk of the same partition.
    pub fn next(self) -> u32 {
        self.hdr.next_chunk.load(Ordering::Relaxed)
    }
    /// # Safety
    /// Every writer of the exchange has finished: the participants passed the scan barrier.
    pub unsafe fn committed(self) -> &'a [u8] {
        let len = self.hdr.committed.load(Ordering::Acquire) as usize;
        unsafe { opt_slice(self.payload, len) }
    }
}

/// Appends blocks to the shared partitions for one participant. It owns the chunks it took from
/// the pool, so a byte range is reserved and written exactly once.
#[repr(C)]
#[derive(Debug)]
pub struct ChunkWriter<'a> {
    coord: ParCoord<'a>,
    pool: ChunkPool,
}
impl<'a> ChunkWriter<'a> {
    pub fn new(coord: ParCoord<'a>) -> Self {
        Self { coord, pool: ChunkPool::default() }
    }
    #[inline]
    pub fn coord(&self) -> ParCoord<'a> {
        self.coord
    }
    /// Append `blk` to partition `part`; `false` when the block does not fit a chunk or the pool is
    /// used up, and the caller spills it.
    pub fn append(&mut self, part: u32, blk: &[u8]) -> bool {
        let Ok(len) = u32::try_from(blk.len()) else {
            return false;
        };
        if len > SIFT_RADIX_PAYLOAD {
            return false;
        }
        let Some((chunk, at)) = self.reserve(part, len) else {
            return false;
        };
        unsafe { chunk.payload.add(at as usize).copy_from_nonoverlapping(blk.as_ptr(), blk.len()) };
        chunk.hdr.committed.fetch_add(len, Ordering::AcqRel);
        true
    }
    fn reserve(&mut self, part: u32, len: u32) -> Option<(Chunk<'a>, u32)> {
        let coord = self.coord;
        let part = &coord.get().parts[part as usize];
        loop {
            let full = match reserve(&part.head, len, SIFT_RADIX_PAYLOAD) {
                Ok((idx, at)) => return coord.chunk(idx).map(|chunk| (chunk, at)),
                Err(full) => full,
            };
            fast_lock_acquire(part.rollover.as_ptr());
            if head_chunk(part.head.load(Ordering::Acquire)) != full {
                fast_lock_release(part.rollover.as_ptr());
                continue;
            }
            let taken = self.take_chunk();
            if let Some((idx, chunk)) = taken {
                chunk.hdr.committed.store(0, Ordering::Relaxed);
                chunk.hdr.next_chunk.store(full, Ordering::Relaxed);
                part.head.swap(head_word(idx, len), Ordering::AcqRel);
            }
            fast_lock_release(part.rollover.as_ptr());
            return taken.map(|(_, chunk)| (chunk, 0));
        }
    }
    fn take_chunk(&mut self) -> Option<(u32, Chunk<'a>)> {
        let coord = self.coord;
        let idx = self.pool.take(&coord.next_free_chunk, coord.max_chunks, coord.n_participants)?;
        coord.chunk(idx).map(|chunk| (idx, chunk))
    }
}
const _: () = assert!(NO_CHUNK == crate::abi::par::SIFT_RADIX_NO_CHUNK);
