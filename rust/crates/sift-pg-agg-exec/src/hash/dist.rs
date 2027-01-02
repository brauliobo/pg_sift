use crate::abi::vec::{align_up, allocate, resize};
use crate::c::sift_host_free;
use crate::guard::{opt_slice, opt_slice_mut};
use core::mem::size_of;
use core::ptr;
use sift_agg_group::keytab::{dist_cells_insert_u64, dist_cells_next_u64, dist_cells_next_wide};
use sift_host::SiftError;
use sift_ht::hash::hash1;
use sift_pg_base::pg::McxtRef;
const DIST_MIN_CELLS: u32 = 16;
const DIST_MIN_ARENA: u64 = 128;
const DIST_CHUNK_BITS: u32 = 32;
const DIST_CHUNK_MAX: u64 = 512u64 << 20;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct DistinctEntry {
    hash: u64,
    len: u32,
    pad: u32,
}
/// The distinct values of one group, in the memory of `cxt`.
///
/// The `cap` cells hold the values themselves, 0 for a free one. In a `wide` set the values are byte strings: a cell is
/// one more than the place of an `DistinctEntry` in the chunks, and the bytes follow the entry.
#[derive(Debug)]
pub struct DistSet {
    cells: *mut u64,
    cap: u32,
    used: u32,
    has_zero: bool,
    wide: bool,
    chunk: *mut *mut u8,
    nchunk: u32,
    chunk_cap: u32,
    arena_used: u64,
    arena_cap: u64,
    final_count: u64,
    arena_bytes: u64,
    cxt: *mut sift_abi::HostMemCtx,
}
impl DistSet {
    crate::pg_safe_fns! {
        alloc(cxt: McxtRef<'_>, final_count: u64) -> Result<*mut Self, SiftError> => {
        let cxt = ptr::from_ref(cxt).cast_mut();
        let empty = Self {
            cells: ptr::null_mut(),
            cap: 0,
            used: 0,
            has_zero: false,
            wide: false,
            chunk: ptr::null_mut(),
            nchunk: 0,
            chunk_cap: 0,
            arena_used: 0,
            arena_cap: 0,
            final_count,
            arena_bytes: 0,
            cxt,
        };
        // SAFETY: the allocation has the size of a set and an alignment of eight bytes, which is that of a set.
        {
            let set = allocate(cxt, size_of::<Self>(), 8, false)?.cast::<Self>();
            set.write(empty);
            Ok(set)
        }
    };
    /// An empty set in `cxt`.
        pub(crate) create(cxt: McxtRef<'_>) -> Result<*mut Self, SiftError> => {
        let set = Self::alloc(cxt, 0)?;
        // SAFETY: `set` was made above and nothing else has it.
        { (*set).resize(DIST_MIN_CELLS).inspect_err(|_| sift_host_free(set))? };
        Ok(set)
    };
    }

    /// A set that is only the number of its values.
    pub(crate) fn counted(cxt: McxtRef<'_>, count: u64) -> Result<*mut Self, SiftError> {
        Self::alloc(cxt, count)
    }

    /// # Safety
    /// `set` must come from `create` or `counted`, and nothing may use it afterwards.
    pub(crate) unsafe fn free(set: *mut Self) {
        unsafe {
            let own = &*set;
            for &chunk in opt_slice(own.chunk, own.nchunk as usize) {
                sift_host_free(chunk);
            }
            for block in [own.chunk.cast::<u8>(), own.cells.cast()] {
                if !block.is_null() {
                    sift_host_free(block);
                }
            }
            sift_host_free(set);
        }
    }

    pub const fn is_wide(&self) -> bool {
        self.wide
    }

    pub fn count(&self) -> u64 {
        self.final_count + u64::from(self.used) + u64::from(self.has_zero)
    }

    pub fn bytes(&self) -> u64 {
        size_of::<Self>() as u64 + u64::from(self.cap) * size_of::<u64>() as u64 + self.arena_bytes
    }

    crate::pg_safe_fns! {
        cells(&self) -> &[u64] => { opt_slice(self.cells, self.cap as usize) };
        cells_mut(&mut self) -> &mut [u64] => { opt_slice_mut(self.cells, self.cap as usize) };
    /// The hash and the bytes of the value `cell` of a wide set stands for.
        entry(&self, cell: u64) -> (u64, &[u8]) => {
        let at = cell - 1;
        // SAFETY: a cell of a wide set comes from `put`, which wrote the entry and its bytes there. Chunks move only
        // under `&mut self`, and what is in them never changes.
        {
            let chunk = opt_slice(self.chunk, self.nchunk as usize)[(at >> DIST_CHUNK_BITS) as usize];
            let off = (at & ((1u64 << DIST_CHUNK_BITS) - 1)) as usize;
            let hdr_sz = size_of::<DistinctEntry>();
            let hdr_b = opt_slice(chunk, off + hdr_sz);
            let entry = &*hdr_b[off..].as_ptr().cast::<DistinctEntry>();
            let full = opt_slice(chunk, off + hdr_sz + entry.len as usize);
            (entry.hash, &full[off + hdr_sz..])
        }
    };
        resize(&mut self, cap: u32) -> Result<(), SiftError> => {
        let mask = cap - 1;
        // SAFETY: the allocation holds `cap` zeroed cells; frees old `self.cells` after rehashing.
        {
            let new = allocate(self.cxt, cap as usize * size_of::<u64>(), 8, true)?.cast::<u64>();
            let cells = opt_slice_mut(new, cap as usize);
            for &cell in self.cells().iter().filter(|&&cell| cell != 0) {
                let hash = if self.wide { self.entry(cell).0 } else { hash1(cell) };
                let mut at = hash as u32 & mask;
                while cells[at as usize] != 0 {
                    at = (at + 1) & mask;
                }
                cells[at as usize] = cell;
            }
            if !self.cells.is_null() {
                sift_host_free(self.cells);
            }
            (self.cells, self.cap) = (new, cap);
        }
        Ok(())
    };
    }

    /// A set takes words or byte strings, as its first value says.
    fn take(&mut self, wide: bool) -> Result<(), SiftError> {
        if self.wide != wide {
            if self.used > 0 || self.has_zero {
                return Err(SiftError::invariant("a set of distinct values got words and byte strings"));
            }
            self.wide = wide;
        }
        Ok(())
    }

    fn reserve(&mut self) -> Result<(), SiftError> {
        if (u64::from(self.used) + 1) * 4 <= u64::from(self.cap) * 3 {
            return Ok(());
        }
        if self.cap > u32::MAX / 2 {
            return Err(SiftError::limit(
                "a group of an aggregate has more distinct values than one set holds",
                "Run the statement with sift.enable_agg = off.",
            ));
        }
        self.resize((self.cap << 1).max(DIST_MIN_CELLS))
    }

    crate::pg_safe_fns! {
    /// Makes room for `size` more bytes in the last chunk, or in a new one.
        arena_room(&mut self, size: u64) -> Result<(), SiftError> => {
        let need = self.arena_used + size;
        if self.nchunk > 0 && need <= self.arena_cap {
            return Ok(());
        }
        // SAFETY: `chunk` has room for `chunk_cap` chunks and `nchunk` of them are allocations of this set.
        {
            if self.nchunk > 0 && need <= DIST_CHUNK_MAX {
                let cap = self.arena_cap.max(DIST_MIN_ARENA).max(need.next_power_of_two()).min(DIST_CHUNK_MAX);
                let last = &mut opt_slice_mut(self.chunk, self.nchunk as usize)[self.nchunk as usize - 1];
                *last = resize(*last, cap as usize)?;
                self.arena_bytes += cap - self.arena_cap;
                self.arena_cap = cap;
                return Ok(());
            }
            let cap = size.max(DIST_MIN_ARENA);
            if self.nchunk == self.chunk_cap {
                let chunk_cap = (self.chunk_cap * 2).max(8);
                let bytes = chunk_cap as usize * size_of::<*mut u8>();
                self.chunk = if self.chunk.is_null() {
                    allocate(self.cxt, bytes, 8, false)?
                } else {
                    resize(self.chunk.cast(), bytes)?
                }
                .cast();
                self.chunk_cap = chunk_cap;
            }
            opt_slice_mut(self.chunk, self.chunk_cap as usize)[self.nchunk as usize] =
                allocate(self.cxt, cap as usize, 8, false)?;
            self.nchunk += 1;
            self.arena_used = 0;
            self.arena_cap = cap;
            self.arena_bytes += cap;
        }
        Ok(())
    };
    /// Stores a byte string and gives its cell.
        put(&mut self, hash: u64, bytes: &[u8]) -> Result<u64, SiftError> => {
        let len = u32::try_from(bytes.len()).map_err(|_| SiftError::invariant("a distinct value of over 4 GB"))?;
        let size = align_up(size_of::<DistinctEntry>() + bytes.len(), 8);
        self.arena_room(size as u64)?;
        let last = self.nchunk as usize - 1;
        let used = self.arena_used as usize;
        let at = ((last as u64) << DIST_CHUNK_BITS) + self.arena_used;
        // SAFETY: `arena_room` left `size` bytes free behind `arena_used`, which is a multiple of eight.
        {
            let chunk = opt_slice(self.chunk, self.nchunk as usize)[last];
            let dst = opt_slice_mut(chunk, self.arena_cap as usize);
            let hdr_sz = size_of::<DistinctEntry>();
            dst[used..].as_mut_ptr().cast::<DistinctEntry>().write(DistinctEntry { hash, len, pad: 0 });
            dst[used + hdr_sz..used + hdr_sz + bytes.len()].copy_from_slice(bytes);
        }
        self.arena_used += size as u64;
        Ok(at + 1)
    };
    }

    /// Adds a word; false when the set has it.
    pub(crate) fn add(&mut self, v: u64) -> Result<bool, SiftError> {
        self.take(false)?;
        if v == 0 {
            return Ok(!core::mem::replace(&mut self.has_zero, true));
        }
        self.reserve()?;
        let inserted = dist_cells_insert_u64(self.cells_mut(), v);
        self.used += u32::from(inserted);
        Ok(inserted)
    }

    /// Adds a byte string; false when the set has it.
    pub(super) fn add_hashed(&mut self, hash: u64, bytes: &[u8]) -> Result<bool, SiftError> {
        self.take(true)?;
        self.reserve()?;
        let mask = self.cap - 1;
        let mut i = hash as u32 & mask;
        loop {
            let cell = self.cells()[i as usize];
            if cell == 0 {
                break;
            }
            if self.entry(cell) == (hash, bytes) {
                return Ok(false);
            }
            i = (i + 1) & mask;
        }
        let cell = self.put(hash, bytes)?;
        self.cells_mut()[i as usize] = cell;
        self.used += 1;
        Ok(true)
    }

    /// The words of the set.
    pub fn words(&self) -> impl Iterator<Item = u64> {
        let (cells, mut pos) = (if self.wide { &[] } else { self.cells() }, 0);
        core::iter::from_fn(move || dist_cells_next_u64(cells, self.has_zero, &mut pos))
    }

    /// The byte strings of the set.
    pub fn strings(&self) -> impl Iterator<Item = &[u8]> {
        let (cells, mut pos) = (if self.wide { self.cells() } else { &[] }, 0);
        core::iter::from_fn(move || dist_cells_next_wide(cells, &mut pos).map(|cell| self.entry(cell).1))
    }
}
