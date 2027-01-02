//! Records of whole words, one stream for each partition of a hash, in the arena of the thread that writes them.
use crate::consts::{SIFT_ARENA_ALIGN, SIFT_RADIX_BITS, SIFT_RADIX_LINE};
use crate::group::cmp::CSiftArena;
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
pub const SIFT_RADIX_PARTS: usize = 1 << SIFT_RADIX_BITS;
const LINE_WORDS: usize = SIFT_RADIX_LINE / WORD;
const WORD: usize = size_of::<u64>();
const BLOCK_FIRST: u32 = 4096;
const RADIX_BLOCK_MAX: u32 = 65_536;
/// The words of a block follow its header.
#[repr(C)]
#[derive(Debug)]
struct Block {
    next: *mut Block,
    used: u32,
    cap: u32,
}
impl Block {
    /// # Safety
    /// `block` is a block of an arena.
    const unsafe fn words(block: *mut Self) -> *mut u64 {
        // SAFETY: the words of a block follow its header, which is aligned like them.
        unsafe { block.add(1).cast() }
    }
}
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct RadixStream {
    head: *mut Block,
    tail: *mut Block,
    records: u64,
}
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug)]
struct Line([u64; LINE_WORDS]);
#[repr(C)]
#[derive(Debug)]
pub struct RadixOut {
    arena: *mut CSiftArena,
    block_max: u32,
    streams: [RadixStream; SIFT_RADIX_PARTS],
    fill: [u8; SIFT_RADIX_PARTS],
    lines: [Line; SIFT_RADIX_PARTS],
}
sift_pg_base::from_zeros!(RadixOut);
#[inline]
fn write_all(dst: &mut [MaybeUninit<u64>], src: &[u64]) {
    assert!(dst.len() == src.len(), "words for another room");
    for (dst, &word) in dst.iter_mut().zip(src) {
        dst.write(word);
    }
}
/// Writes one record from its first word on. Words that are not written are zero.
#[derive(Debug)]
pub struct RecordWriter<'r> {
    rest: &'r mut [MaybeUninit<u64>],
}
impl RecordWriter<'_> {
    fn take(&mut self, n: usize) -> &mut [MaybeUninit<u64>] {
        assert!(n <= self.rest.len(), "a record is longer than its room");
        let (words, rest) = core::mem::take(&mut self.rest).split_at_mut(n);
        self.rest = rest;
        words
    }
    #[inline]
    pub fn word(&mut self, word: u64) {
        self.take(1)[0].write(word);
    }
    #[inline]
    pub fn words(&mut self, words: &[u64]) {
        write_all(self.take(words.len()), words);
    }
    /// The bytes of a text, filled up with zeros to whole words.
    #[inline]
    pub fn text(&mut self, text: &[u8]) {
        let (words, tail) = text.as_chunks::<WORD>();
        for (dst, word) in self.take(words.len()).iter_mut().zip(words) {
            dst.write(u64::from_ne_bytes(*word));
        }
        if !tail.is_empty() {
            let mut last = [0; WORD];
            last[..tail.len()].copy_from_slice(tail);
            self.word(u64::from_ne_bytes(last));
        }
    }
}
struct RadixMark {
    arena_used: usize,
    streams: [RadixStream; SIFT_RADIX_PARTS],
    used: [u32; SIFT_RADIX_PARTS],
    fill: [u8; SIFT_RADIX_PARTS],
    lines: [Line; SIFT_RADIX_PARTS],
}
#[inline]
pub const fn radix_part(hash: u64) -> u32 {
    (hash >> (64 - SIFT_RADIX_BITS)) as u32
}
impl RadixOut {
    /// Starts with no records.
    ///
    /// # Safety
    /// The arena lives as long as this value is used and is not reset. Nobody else uses it while a method runs that
    /// takes `&mut self`.
    pub unsafe fn init(&mut self, arena: *mut CSiftArena) {
        *self = Self::new_zeroed();
        self.arena = arena;
        // SAFETY: the caller gives a live arena.
        let scaled = unsafe { (*arena).cap } / (SIFT_RADIX_PARTS * 8);
        self.block_max = scaled.clamp(BLOCK_FIRST as usize, RADIX_BLOCK_MAX as usize) as u32;
    }
    /// Whether the arena surely has room for records of `bytes` bytes, whatever their partitions are.
    #[inline]
    pub fn has_room(&self, bytes: u64) -> bool {
        // SAFETY: `init` was promised a live arena.
        let Some(arena) = (unsafe { self.arena.as_ref() }) else { return false };
        let free = (arena.cap - arena.used) as u64;
        let parts = SIFT_RADIX_PARTS as u64;
        let blocks = 2 * bytes / u64::from(BLOCK_FIRST) + parts;
        bytes <= free / 2
            && free >= 2 * bytes + blocks * (16 + SIFT_ARENA_ALIGN as u64) + parts * u64::from(self.block_max)
    }
    /// The number of records in a partition.
    #[inline]
    pub fn records(&self, part: usize) -> u64 {
        self.streams[part].records
    }
    /// Adds a record of `len` words that `write` gives. `false`: the arena is full.
    #[inline]
    #[must_use]
    pub fn put(&mut self, part: u32, len: usize, write: impl FnOnce(&mut RecordWriter<'_>)) -> bool {
        let part = part as usize;
        let mut at = usize::from(self.fill[part]);
        if len > LINE_WORDS - at {
            if !self.flush(part) {
                return false;
            }
            at = 0;
        }
        let room = if len > LINE_WORDS {
            let Some(room) = self.block_room(part, len) else { return false };
            room
        } else {
            self.fill[part] = (at + len) as u8;
            let line = &mut self.lines[part].0[at..at + len];
            // SAFETY: the writer below initializes every word, and it gives out no other access to them.
            unsafe { &mut *(ptr::from_mut(line) as *mut [MaybeUninit<u64>]) }
        };
        let mut writer = RecordWriter { rest: room };
        write(&mut writer);
        writer.rest.fill(MaybeUninit::new(0));
        self.streams[part].records += 1;
        true
    }
    #[cold]
    #[inline(never)]
    fn flush(&mut self, part: usize) -> bool {
        let fill = usize::from(self.fill[part]);
        if fill == 0 {
            return true;
        }
        let line = self.lines[part];
        let Some(room) = self.block_room(part, fill) else { return false };
        if let Ok(room) = room.try_into() {
            copy_line(room, &line);
        } else {
            write_all(room, &line.0[..fill]);
        }
        self.fill[part] = 0;
        true
    }
    fn block_room(&mut self, part: usize, words: usize) -> Option<&mut [MaybeUninit<u64>]> {
        let len = u32::try_from(words * WORD).ok()?;
        let stream = &mut self.streams[part];
        // SAFETY: blocks lie in the arena that `init` was promised, and only this value reaches them.
        unsafe {
            let mut block = stream.tail;
            if block.is_null() || (*block).cap - (*block).used < len {
                let grow =
                    if block.is_null() { BLOCK_FIRST } else { (*block).cap.saturating_mul(2).min(self.block_max) };
                let cap = len.max(grow);
                let bytes = size_of::<Block>() + cap as usize;
                let new = self.arena.as_mut()?.alloc(bytes, SIFT_ARENA_ALIGN, false).cast::<Block>();
                if new.is_null() {
                    return None;
                }
                new.write(Block { next: ptr::null_mut(), used: 0, cap });
                if block.is_null() {
                    stream.head = new;
                } else {
                    (*block).next = new;
                }
                stream.tail = new;
                block = new;
            }
            let at = (*block).used as usize / WORD;
            (*block).used += len;
            Some(opt_slice_mut(Block::words(block).cast::<MaybeUninit<u64>>().add(at), words))
        }
    }
    /// The records of a partition in slices that each hold whole records. A thread that did not write them reads them
    /// only after the writer called [`publish`].
    pub fn chunks(&self, part: usize) -> impl Iterator<Item = &[u64]> {
        // SAFETY: the blocks live as long as the arena, and `put` initialized the words up to `used`.
        unsafe {
            let next = |block: &&Block| block.next.as_ref();
            let blocks = core::iter::successors(self.streams[part].head.as_ref(), next)
                .map(|block| opt_slice(Block::words(ptr::from_ref(block).cast_mut()), block.used as usize / WORD));
            blocks.chain([&self.lines[part].0[..self.fill[part].into()]]).filter(|chunk| !chunk.is_empty())
        }
    }
    /// Runs `write` and takes back all its records when it returns `false`.
    pub fn all_or_nothing(&mut self, write: impl FnOnce(&mut Self) -> bool) -> bool {
        // SAFETY: as in `block_room`; blocks behind the mark are unlinked before the arena takes their memory back.
        unsafe {
            let used = self.streams.map(|s| s.tail.as_ref().map_or(0, |block| block.used));
            let mark = RadixMark {
                arena_used: self.arena.as_ref().map_or(0, |arena| arena.used),
                streams: self.streams,
                used,
                fill: self.fill,
                lines: self.lines,
            };
            if write(self) {
                return true;
            }
            (self.streams, self.fill, self.lines) = (mark.streams, mark.fill, mark.lines);
            for (stream, used) in self.streams.iter().zip(mark.used) {
                if let Some(block) = stream.tail.as_mut() {
                    (block.next, block.used) = (ptr::null_mut(), used);
                }
            }
            if let Some(arena) = self.arena.as_mut() {
                arena.used = mark.arena_used;
            }
        }
        false
    }
}
/// Copies a full line past the caches, because its next reader is another thread.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline]
fn copy_line(dst: &mut [MaybeUninit<u64>; LINE_WORDS], src: &Line) {
    use core::arch::x86_64::{__m128i, _mm_load_si128, _mm_stream_si128};
    if !dst.as_ptr().cast::<__m128i>().is_aligned() {
        write_all(dst, &src.0);
        return;
    }
    let (dst, src) = (dst.as_mut_ptr().cast::<__m128i>(), src.0.as_ptr().cast::<__m128i>());
    for i in 0..SIFT_RADIX_LINE / size_of::<__m128i>() {
        // SAFETY: both hold a whole line, `src` is aligned by its type and `dst` was checked.
        unsafe { _mm_stream_si128(dst.add(i), _mm_load_si128(src.add(i))) };
    }
}
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[inline]
fn copy_line(dst: &mut [MaybeUninit<u64>; LINE_WORDS], src: &Line) {
    write_all(dst, &src.0);
}
/// Makes the records of this thread visible to the threads it hands them to.
pub fn publish() {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    // SAFETY: every x86-64 processor has the instruction.
    unsafe {
        core::arch::x86_64::_mm_sfence();
    }
}
